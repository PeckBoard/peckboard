use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use extism::{Manifest as ExtismManifest, Plugin, PluginBuilder, Wasm};
use tokio::sync::Mutex;
use tracing::{error, info, warn};

use serde::Serialize;

use super::hooks::{
    HTTP_AUTHED_HOOK, HTTP_REQUEST_HOOK, HookResult, MCP_TOOL_INVOKE_HOOK, PROVIDER_INTERRUPT_HOOK,
    PROVIDER_MODELS_HOOK, PROVIDER_REGISTER_HOOK, PROVIDER_SEND_HOOK, PluginHttpOutcome,
    PluginHttpResponse, PluginManifest, PluginMcpToolEntry, SidebarItem, SidebarItemEntry,
    UiPanelEntry, Verdict,
};
use crate::db::Db;
use crate::db::crud::{APPROVAL_APPROVED, APPROVAL_DENIED};
use crate::plugin::settings::{FieldKind, SettingsSchema};

const MEMORY_LIMIT_PAGES: u32 = 2048; // 128 MB (64 KB per page)

/// Per-linear-memory virtual address-space reservation handed to wasmtime.
///
/// wasmtime reserves **4 GiB of address space per linear memory** by default
/// (plus a 32 MiB guard) so it can elide bounds checks. `with_memory_max`
/// above only installs a runtime `ResourceLimiter` that *caps growth* — it
/// does nothing to this reservation. Multiplied across every plugin instance
/// and each one's extism runtime kernel memory, the default inflates the
/// process's virtual size (VSZ) into the tens of GiB. It's unbacked
/// reservation, not resident memory (RSS), but it's alarming in `top` and a
/// real hazard under `RLIMIT_AS` / strict overcommit.
///
/// Our plugins never grow past `MEMORY_LIMIT_PAGES`, so reserve exactly that
/// and let wasmtime relocate the memory (the default `memory_may_move`) on the
/// rare occasion a plugin grows into it. Passed via
/// `PluginBuilder::with_wasmtime_config`, which leaves these memory tunables
/// untouched (it only overrides epoch/fuel/exceptions/cache).
const MEMORY_RESERVATION_BYTES: u64 = MEMORY_LIMIT_PAGES as u64 * 64 * 1024; // 128 MB
/// Default per-call budget for a plugin hook. It is wall-clock and covers the
/// host calls a plugin makes (DB reads, model listing, exec), not just guest
/// CPU — and a call that overruns it traps, rebuilds the instance, and fails
/// the request. The old 2 s default blanked plugin pages whenever a host call
/// was slow (live incident 2026-10: story-writer `/defaults`, session-control
/// `/pickers`, pr-review `/state`). Still bounds a genuinely hung plugin.
const CALL_TIMEOUT: Duration = Duration::from_secs(15);
/// Ceiling for a manifest-declared `call_timeout_secs`. Bounds how long a
/// misbehaving plugin can pin one of its per-plugin mutexes, while leaving
/// room for genuinely slow tool work (e.g. a certificate issuance driven
/// through an outbound HTTP host call, or an `ssh_run` command running up
/// to its 600s tool-side cap).
const MAX_CALL_TIMEOUT: Duration = Duration::from_secs(610);

/// Ceiling for a manifest-declared `concurrency` (see
/// [`crate::plugin::hooks::PluginManifest::concurrency`]): how many pooled
/// wasm instances one plugin may run concurrent calls on. Each instance
/// reserves [`MEMORY_RESERVATION_BYTES`] of address space, so the cap bounds
/// the worst case per plugin.
const MAX_PLUGIN_CONCURRENCY: u32 = 4;
/// Default per-call budget for a `provider.send` dispatch (one full agent
/// turn, HTTP round-trips included). Deliberately ABOVE the normal
/// 15 s default hook budget: extism pins the call timeout per instance, so a plugin
/// declaring `provider.send` is built with at least this budget — which also
/// raises the ceiling for its ordinary hook calls. Overridable via
/// `--provider-send-timeout-secs` / `PECKBOARD_PROVIDER_SEND_TIMEOUT_SECS`
/// (see [`PluginManager::with_provider_send_timeout`]).
const DEFAULT_PROVIDER_SEND_TIMEOUT: Duration = Duration::from_secs(300);
/// First-party plugins whose WASM ships embedded in the binary. Provider ids
/// used to extract as WASM too, but turns now run on crate [`AgentProvider`]s
/// (`plugin::crates`) — those ids are skipped at extract/auto-approve so a
/// leftover `.wasm` cannot collide with the crate. `session-control` is the
/// one bundled crate that still EXECUTES as WASM: its crate builds a cdylib
/// embedded here, and it must be extracted and auto-approved to serve its
/// MCP tools, orchestrator engine, and page.
pub const FIRST_PARTY_PLUGIN_IDS: &[&str] = &[
    "claude",
    "grok",
    "gemini",
    "cursor",
    "kimi",
    "codex",
    "ollama",
    "openai-compat",
    "mock",
    "session-control",
];

#[derive(rust_embed::Embed)]
#[folder = "peck-plugins-wasm/"]
struct FirstPartyWasm;

/// A provider plugin's registration staging slot: written by its
/// `peckboard_register_provider` host function, drained by
/// `sync_plugin_providers` after a `provider.register` dispatch.
type PendingProviderSlot =
    Arc<std::sync::RwLock<Option<crate::provider::plugin_provider::ProviderRegistration>>>;

/// Builds one wasm instance of a plugin, parameterized by the call budget
/// and the trusted-context slots that instance's host functions read — the
/// slots are per-instance so pooled instances never share context state.
type InstanceBuilder = dyn Fn(
        Duration,
        Arc<std::sync::RwLock<Option<crate::plugin::host::InvocationContext>>>,
        Arc<std::sync::RwLock<Option<crate::plugin::host::UserContext>>>,
    ) -> anyhow::Result<Plugin>
    + Send
    + Sync;

/// The complete set of hook names Peckboard actually dispatches. A
/// plugin manifest may only register handlers for hooks in this list;
/// anything else is rejected at load time.
///
/// Without this gate a malicious plugin could claim it handles
/// `mcp.token.issue.before` (a hook that can short-circuit token
/// minting via `Verdict::Cancel`) and silently break worker
/// dispatch — or, worse, modify payloads on hooks the user never
/// expected to be plugin-controllable. Pinning the set in code means
/// only hooks we've thought through ever fire plugin code.
///
/// When you add a new dispatched hook in the codebase, add its name
/// here too. The corresponding test below will catch the omission if
/// you forget.
pub const ALLOWED_HOOKS: &[&str] = &[
    "card.create.before",
    "card.step.after",
    "card.update.before",
    "card.priorities.list",
    "http.request.authed",
    "http.request.before",
    "mcp.config.delete.after",
    "mcp.config.write.after",
    "mcp.config.write.before",
    "mcp.token.issue.after",
    "mcp.token.issue.before",
    "mcp.token.revoke.after",
    "mcp.tool.call.after",
    "mcp.tool.call.before",
    "mcp.tool.call.failed",
    "mcp.tool.invoke",
    "project.paused",
    "provider.interrupt",
    "provider.models",
    "provider.register",
    "provider.send",
    "question.pending",
    "session.agent.ended",
    "session.message.before",
    "session.prehatch.answer",
    "session.prehatch.cancel",
    "session.reference.resolve",
    "session.user.answer",
    "terminal.host.resolve",
    "terminal.hosts.list",
    "timer.tick",
    "todo",
    "worker.blocked",
];
/// The complete set of host capabilities a WASM plugin may request in its
/// manifest `permissions`. Like [`ALLOWED_HOOKS`] this is pinned in code:
/// a plugin declaring anything outside it fails to load, so only
/// capabilities we've designed a host-function gate for can ever be granted.
/// Each maps to one or more host functions in `src/plugin/host.rs` (or a
/// manifest capability) that refuse unless the permission was granted.
pub const ALLOWED_PERMISSIONS: &[&str] = &[
    "cards_write",          // peckboard_update_card — update an existing card's fields
    "ask_user",             // peckboard_ask_user / peckboard_get_answer — prompt the caller's user
    "broadcast",            // peckboard_broadcast — push a namespaced ws event
    "browser_runs_read",    // peckboard_browser_runs / _run / _run_frame — recorded test runs
    "contribute_sidebar",   // declare sidebar_items
    "data_store",           // peckboard_store_* — plugin-owned document store
    "event_append",         // peckboard_append_event
    "http_fetch",           // peckboard_http_fetch — outbound public-web GET/HEAD
    "process_exec",         // peckboard_exec — run an allowlisted command in the caller's folder
    "http_request", // peckboard_http_request — outbound HTTP, any method, LAN/loopback allowed (integrating self-hosted services)
    "models_read", // peckboard_list_models — thinking-model catalog METADATA (ids, display names, tiers, account ids); never credentials or tokens
    "process_exec_any", // peckboard_exec_any — run ANY folder-contained command (after approval)
    "project_files_read", // peckboard_list_project_files / read_file / read_file_base64
    "project_files_write", // peckboard_write_file — write a file under the session/project folder
    "register_provider", // peckboard_register_provider / _emit_provider_event / _provider_should_stop / _provider_get_session / _provider_get_mcp_config / _provider_spawn / _read_line / _write_stdin / _read_stdin / _kill / _account_env / _write_file / _probe / _list_accounts / _invoke_mcp / _take_message — register an AI provider and drive its turns (HTTP, CLI, or MCP tools)
    "provide_mcp_tools", // declare mcp_tools (mcp.tool.invoke)
    "ssh", // peckboard_ssh_probe / _exec / _read_file / _write_file — connect to remote SSH hosts, run commands, transfer files; and answer terminal.host.resolve / terminal.hosts.list so core can open interactive shells on the plugin's hosts
    "ssh_keys", // peckboard_ssh_key_list, and Auth::KeyRef in peckboard_ssh_* — list vault-key METADATA and use a vault key by id; never exposes private key material, ciphertext, nonce, or passphrase
    "session_dispatch", // peckboard_dispatch_capture / resume_session
    "session_control", // peckboard_interrupt_session / terminate_agent / clear_session / send_message — same-folder free; cross-folder needs Always/Once
    "session_orchestrate", // peckboard_orchestrate_send / _create_session / _set_prompt / _session_state / _terminate — unattended session control from lifecycle dispatches (timer.tick, session.agent.ended): folder-blind, no per-call approval; the user grants it once at plugin approval
    "session_read",        // peckboard_get_session / list_sessions
    "session_write",       // peckboard_create_session / update_session
    "session_prompt_write", // peckboard_set_session_system_prompt — set/clear a visible session's standing instructions
    "user_authority",       // serve authenticated UI + act under the user (ui_routes)
    "worker_questions", // peckboard_session_questions / peckboard_answer_question — read pending user questions (full payloads) and resolve them under user authority
];

/// Plugin permissions that grant folder-blind, cross-session administrative
/// power (`session_control`'s `find_session` / `clear_session` /
/// `send_message` / `interrupt_session` / `terminate_agent` are deliberately
/// NOT scoped to a folder — see `src/plugin/host.rs`'s session-control host
/// functions). A worker session's role gate
/// (`worker_hidden_tool_names` in `service/mcp_server/schemas.rs`) refuses
/// this same class of core tool by name; plugin-owned tools need the same
/// treatment, but by declaring plugin rather than by name, since a plugin
/// can ship new administrative tools without a core change. Every mcp_tool
/// of a plugin holding one of these permissions is worker-denied by default
/// in [`PluginManager::mcp_tools`] — a manifest can opt a specific tool back
/// in via `PluginMcpTool::worker_allowed`.
pub const WORKER_FORBIDDEN_PLUGIN_PERMISSIONS: &[&str] = &["session_control"];

/// Resolve one `mcp_tool`'s worker-role verdict from its declaring plugin's
/// permissions and its own manifest override. Pure and standalone (no
/// loaded-plugin/wasm dependency) so it's unit-testable without spinning up
/// a real plugin — [`PluginManager::mcp_tools`] is the only caller.
fn resolve_worker_allowed(plugin_permissions: &[String], tool_worker_allowed: bool) -> bool {
    let plugin_forbidden = plugin_permissions
        .iter()
        .any(|p| WORKER_FORBIDDEN_PLUGIN_PERMISSIONS.contains(&p.as_str()));
    !plugin_forbidden || tool_worker_allowed
}

/// Whether an operator has approved the set of hooks a loaded plugin
/// declares. A plugin is **inert** — no hook fires, no `/plugin-api`
/// route dispatches, no ui_panel surfaces, and its `init` is not even
/// run — unless it is [`ApprovalState::Approved`].
///
/// The grant is recorded against the plugin's *exact* declared hook set
/// (see [`canonical_hooks`]), so a plugin whose hooks change since it was
/// last decided on drops back to `Pending` rather than inheriting an old
/// approval — an attacker can't swap the `.wasm` for one that claims more
/// hooks and ride a stale grant.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ApprovalState {
    /// No stored decision matches the plugin's current hook set — awaiting
    /// the operator. The default for a newly-installed plugin.
    Pending,
    /// Operator denied this hook set. Inert until explicitly re-approved.
    Denied,
    /// Operator approved this hook set and `init` has been run. Active.
    Approved,
}

/// A loaded plugin instance.
///
/// `plugin` is wrapped in its own `Mutex` so concurrent dispatches of
/// different hooks (or the same hook against different plugins) don't
/// serialise on a single PluginManager-wide lock. The Plugin type
/// isn't `Sync` and `call` takes `&mut self`, so we need a per-plugin
/// mutex either way; placing it here means the outer `plugins` lock
/// is only held while we *find* the plugins to dispatch to, not
/// across the (up to 2-second) extism call.
struct LoadedPlugin {
    name: String,
    manifest: PluginManifest,
    /// Dedicated second instance for the `provider.*` hook family: one
    /// `provider.send` turn can hold an instance for the whole provider
    /// budget (default 300 s), and routing the family here keeps the main
    /// instance — the plugin's HTTP/MCP/notify surface — responsive while a
    /// turn runs. `None` unless the manifest declares `provider.send`.
    provider_plugin: Option<Arc<Mutex<PluginCell>>>,
    /// The plugin's non-provider wasm instances. One instance by default
    /// (calls serialize, the behaviour every plugin was written against);
    /// grows on contention up to the manifest's `concurrency` cap for
    /// plugins that opted in. Each pooled instance carries its own trusted
    /// context slots — see [`PluginInstance`].
    pool: Arc<PluginPool>,
    /// Canonical (sorted, newline-joined) form of `manifest.hooks` — the
    /// exact string an approval decision is stored and compared against.
    hooks_canonical: String,
    /// Whether the operator has approved this plugin's hook set.
    approval: ApprovalState,
    /// `Some(error)` if `init` was run (on approval) but failed; the plugin
    /// is then treated as inactive even though the hook set was approved.
    init_error: Option<String>,
    /// Staging slot the `peckboard_register_provider` host function writes
    /// into. `sync_plugin_providers` clears it, dispatches the plugin's
    /// `provider.register` hook, then applies whatever the plugin staged.
    pending_provider: PendingProviderSlot,
    /// Host-side runtime counters (calls, errors, busy time), shared with
    /// [`PluginCell::call_handle`]; snapshotted into the catalog entry.
    stats: Arc<PluginRuntimeStats>,
    /// Size of the installed `.wasm` on disk, captured at load (0 when the
    /// file wasn't readable at that moment).
    wasm_bytes: u64,
}

impl LoadedPlugin {
    /// A plugin is active — eligible for hook dispatch, route serving, and
    /// ui_panel surfacing — only once its hook set is approved AND its
    /// deferred `init` succeeded.
    fn is_active(&self) -> bool {
        self.approval == ApprovalState::Approved && self.init_error.is_none()
    }

    /// The wire status label the `/api/plugins` catalog reports.
    fn status_label(&self) -> &'static str {
        status_label(&self.approval, &self.init_error)
    }

    /// Build the `/api/plugins` catalog entry for this plugin. One place so
    /// every construction site (`wasm_plugins`, `install`, `decide`) carries
    /// the same manifest-sourced metadata.
    fn to_info(&self) -> WasmPluginInfo {
        WasmPluginInfo {
            name: self.name.clone(),
            description: self.manifest.description.clone(),
            version: self.manifest.version.clone(),
            repository: self.manifest.repository.clone(),
            hooks: self.manifest.hooks.clone(),
            permissions: self.manifest.permissions.clone(),
            settings_schema: SettingsSchema::new(self.manifest.settings.clone()),
            status: self.status_label(),
            error: self.init_error.clone(),
            stability: self.manifest.stability,
            stats: self.stats.snapshot(self.wasm_bytes),
        }
    }
}

/// The wire status label for an approval state: `pending`, `denied`,
/// `approved`, or `init_failed` (approved but its deferred `init` failed).
fn status_label(approval: &ApprovalState, init_error: &Option<String>) -> &'static str {
    match approval {
        ApprovalState::Pending => "pending",
        ApprovalState::Denied => "denied",
        ApprovalState::Approved if init_error.is_some() => "init_failed",
        ApprovalState::Approved => "approved",
    }
}

/// Resolve the approval state a plugin loads in, given the operator's
/// stored decision (if any) and the hook set the plugin *currently*
/// declares. A decision only counts when it was made against the same
/// canonical hook set; otherwise the plugin is `Pending` — this is what
/// stops a swapped `.wasm` that declares new hooks from inheriting an old
/// approval.
fn resolve_approval(
    stored: Option<&crate::db::models::PluginApprovalRow>,
    hooks_canonical: &str,
) -> ApprovalState {
    match stored {
        Some(row) if row.hooks == hooks_canonical && row.status == APPROVAL_APPROVED => {
            ApprovalState::Approved
        }
        Some(row) if row.hooks == hooks_canonical && row.status == APPROVAL_DENIED => {
            ApprovalState::Denied
        }
        _ => ApprovalState::Pending,
    }
}

/// One loaded WASM plugin's approval state, for the `/api/plugins`
/// catalog and the approval prompt. `status` is one of `pending`,
/// `approved`, `denied`, or `init_failed`.
#[derive(Debug, Clone, Serialize)]
pub struct WasmPluginInfo {
    /// The plugin's id (its `.wasm` file stem).
    pub name: String,
    /// Self-reported summary, version, and source repository from the
    /// plugin's manifest (all required there) — shown on the plugin's card.
    pub description: String,
    pub version: String,
    pub repository: String,
    /// Every hook the plugin declares — what the operator is approving.
    pub hooks: Vec<String>,
    /// Host permissions the plugin requests — also part of the approval.
    pub permissions: Vec<String>,
    /// Operator-editable settings the plugin declares (possibly empty), so
    /// the catalog carries the schema in the one request the UI already
    /// makes — same shape as a built-in plugin's `settings_schema`.
    pub settings_schema: SettingsSchema,
    pub status: &'static str,
    /// Present only when `status` is `init_failed`.
    pub error: Option<String>,
    /// Manifest-declared maturity (`stable` unless the plugin says otherwise).
    pub stability: crate::plugin::hooks::PluginStability,
    /// Runtime usage counters + wasm size, for the plugins page.
    pub stats: WasmPluginStats,
}

/// Host-side runtime counters for one loaded plugin. Updated at the single
/// dispatch choke point ([`PluginCell::call_handle`]) and read lock-free by
/// the `/api/plugins` catalog — a stats read must never queue behind a
/// running wasm call.
#[derive(Default)]
pub struct PluginRuntimeStats {
    /// Completed `handle` calls, every hook.
    calls: AtomicU64,
    /// Calls that returned an error (trap, epoch timeout, poisoned instance).
    errors: AtomicU64,
    /// Instance rebuilds after a failed call (the healing path).
    rebuilds: AtomicU64,
    /// Total wall-clock time spent inside `handle`, microseconds.
    busy_micros: AtomicU64,
    /// Duration of the most recent call, microseconds.
    last_call_micros: AtomicU64,
    /// Unix millis when the most recent call finished (0 = never called).
    last_call_unix_ms: AtomicU64,
}

impl PluginRuntimeStats {
    /// Record one finished `handle` call.
    fn record_call(&self, elapsed: Duration, failed: bool) {
        let micros = elapsed.as_micros().min(u64::MAX as u128) as u64;
        self.calls.fetch_add(1, Ordering::Relaxed);
        if failed {
            self.errors.fetch_add(1, Ordering::Relaxed);
        }
        self.busy_micros.fetch_add(micros, Ordering::Relaxed);
        self.last_call_micros.store(micros, Ordering::Relaxed);
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
            .unwrap_or(0);
        self.last_call_unix_ms.store(now_ms, Ordering::Relaxed);
    }

    /// Count one instance rebuild (the healing path).
    fn record_rebuild(&self) {
        self.rebuilds.fetch_add(1, Ordering::Relaxed);
    }

    /// Wire-shape snapshot for the catalog entry.
    fn snapshot(&self, wasm_bytes: u64) -> WasmPluginStats {
        let calls = self.calls.load(Ordering::Relaxed);
        let last_ms = self.last_call_unix_ms.load(Ordering::Relaxed);
        WasmPluginStats {
            calls,
            errors: self.errors.load(Ordering::Relaxed),
            rebuilds: self.rebuilds.load(Ordering::Relaxed),
            busy_ms: self.busy_micros.load(Ordering::Relaxed) / 1_000,
            last_call_ms: (calls > 0)
                .then(|| self.last_call_micros.load(Ordering::Relaxed) / 1_000),
            last_call_at: (last_ms > 0).then(|| {
                chrono::DateTime::<chrono::Utc>::from_timestamp_millis(last_ms as i64)
                    .map(|t| t.to_rfc3339())
                    .unwrap_or_default()
            }),
            wasm_bytes,
        }
    }
}

/// Per-plugin resource usage the `/api/plugins` catalog reports — what the
/// plugins page renders on each installed plugin's card.
#[derive(Debug, Clone, Serialize, Default)]
pub struct WasmPluginStats {
    pub calls: u64,
    pub errors: u64,
    pub rebuilds: u64,
    /// Total wall-clock time spent executing this plugin, milliseconds.
    pub busy_ms: u64,
    /// Most recent call's duration, milliseconds.
    pub last_call_ms: Option<u64>,
    /// RFC3339 completion time of the most recent call.
    pub last_call_at: Option<String>,
    /// Installed `.wasm` size on disk.
    pub wasm_bytes: u64,
}

/// Canonical form of a hook set for approval storage and comparison:
/// sorted, de-duplicated, and newline-joined, so two set-equal hook lists
/// in any order produce the same string. Binding an approval to this
/// string means re-ordering hooks doesn't force a re-prompt, but adding or
/// removing one does.
fn canonical_hooks(hooks: &[String]) -> String {
    let mut sorted: Vec<&str> = hooks.iter().map(|h| h.as_str()).collect();
    sorted.sort_unstable();
    sorted.dedup();
    sorted.join("\n")
}

/// Canonical fingerprint of the full grant an operator approves: the hook set
/// (see [`canonical_hooks`]) plus the requested permission set. Changing
/// either re-prompts. **Backward compatible:** a plugin that requests no
/// permissions produces exactly the old hooks-only string, so approvals made
/// before permissions existed still match and don't force a re-prompt.
fn canonical_grant(hooks: &[String], permissions: &[String]) -> String {
    let h = canonical_hooks(hooks);
    if permissions.is_empty() {
        return h;
    }
    let mut perms: Vec<&str> = permissions.iter().map(|p| p.as_str()).collect();
    perms.sort_unstable();
    perms.dedup();
    format!("{h}\u{1f}perm:{}", perms.join("\n"))
}

/// Whether `id` is a safe bare plugin id — usable verbatim as a `.wasm`
/// filename with no path traversal or separators. Matches the registry's
/// `^[a-z0-9_-]+$`, so an install can't write outside the plugins dir or
/// clobber an arbitrary file via a crafted id.
fn is_safe_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// The plugin id of a `.wasm` file whose id now belongs to a first-party
/// provider crate (e.g. a leftover registry `openai-compat.wasm`). Loading
/// it would race the crate for the same provider id, so boot skips it; the
/// file is left on disk.
fn crate_owned_wasm_id(path: &Path) -> Option<&str> {
    path.file_stem()
        .and_then(|s| s.to_str())
        .filter(|id| crate::plugin::crates::is_crate_provider_id(id))
}

/// Whether `name` is a safe MCP tool name a plugin may declare: lowercase
/// ascii, digits, and underscore, non-empty and bounded. Keeps plugin tool
/// names in the same shape as core's (`spin_up_experts`, `list_cards`) so the
/// merged `tools/list` is uniform and a crafted name can't inject odd
/// characters into the protocol surface.
fn is_safe_mcp_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Validate a plugin's declared `mcp_tools` at load time. A plugin that
/// declares any MCP tool MUST also declare the terminal `mcp.tool.invoke`
/// hook (else core merges its tools into the worker `tools/list` but has no
/// way to dispatch a call to them), and every tool needs a safe name, a
/// non-empty description, and an object (or absent) input schema. Returns an
/// error naming the first problem; `Ok(())` when there are no tools.
fn validate_mcp_tools(name: &str, manifest: &PluginManifest) -> anyhow::Result<()> {
    if manifest.mcp_tools.is_empty() {
        return Ok(());
    }
    if !manifest.hooks.iter().any(|h| h == MCP_TOOL_INVOKE_HOOK) {
        anyhow::bail!(
            "plugin '{name}' declares mcp_tools but not the '{MCP_TOOL_INVOKE_HOOK}' \
             hook needed to dispatch them",
        );
    }
    if !manifest
        .permissions
        .iter()
        .any(|p| p == "provide_mcp_tools")
    {
        anyhow::bail!(
            "plugin '{name}' declares mcp_tools but not the 'provide_mcp_tools' permission",
        );
    }
    for tool in &manifest.mcp_tools {
        if !is_safe_mcp_tool_name(&tool.name) {
            anyhow::bail!(
                "plugin '{name}' declares mcp_tool with invalid name '{}' \
                 (expected ^[a-z0-9_]+$)",
                tool.name,
            );
        }
        if tool.description.trim().is_empty() {
            anyhow::bail!(
                "plugin '{name}' mcp_tool '{}' has an empty description",
                tool.name,
            );
        }
        if !tool.input_schema.is_null() && !tool.input_schema.is_object() {
            anyhow::bail!(
                "plugin '{name}' mcp_tool '{}' input_schema must be a JSON object",
                tool.name,
            );
        }
    }
    Ok(())
}

/// Ceiling on manifest-declared settings fields. No realistic plugin needs
/// more, and the cap keeps a hostile manifest from bloating the catalog
/// payload and the settings form.
const MAX_SETTINGS_FIELDS: usize = 32;

/// Validate a plugin's declared `settings` at load time: a bounded field
/// count, safe snake_case keys (same shape as MCP tool names — they are
/// storage keys and wire identifiers), unique keys, non-empty titles, and
/// enum fields with at least one option. Returns an error naming the first
/// problem; `Ok(())` when there are no settings.
fn validate_settings(name: &str, manifest: &PluginManifest) -> anyhow::Result<()> {
    if manifest.settings.is_empty() {
        return Ok(());
    }
    if manifest.settings.len() > MAX_SETTINGS_FIELDS {
        anyhow::bail!(
            "plugin '{name}' declares {} settings fields (max {MAX_SETTINGS_FIELDS})",
            manifest.settings.len(),
        );
    }
    let mut seen = std::collections::HashSet::new();
    for field in &manifest.settings {
        if !is_safe_mcp_tool_name(&field.key) {
            anyhow::bail!(
                "plugin '{name}' declares setting with invalid key '{}' \
                 (expected ^[a-z0-9_]+$)",
                field.key,
            );
        }
        if !seen.insert(field.key.as_str()) {
            anyhow::bail!(
                "plugin '{name}' declares duplicate setting key '{}'",
                field.key,
            );
        }
        if field.title.trim().is_empty() {
            anyhow::bail!("plugin '{name}' setting '{}' has an empty title", field.key);
        }
        if let FieldKind::Enum { options, .. } = &field.kind
            && options.is_empty()
        {
            anyhow::bail!(
                "plugin '{name}' enum setting '{}' has no options",
                field.key
            );
        }
    }
    Ok(())
}
/// Run a plugin's `init` export with its per-plugin config block. Returns
/// the error string (for surfacing as `init_failed`) on failure.
fn run_init(plugin: &mut Plugin, config: String) -> Result<(), String> {
    plugin
        .call::<String, String>("init", config)
        .map(|_| ())
        .map_err(|e| e.to_string())
}
/// A live extism instance plus everything needed to rebuild it in place.
///
/// extism never reinstantiates a non-WASI guest after a failed call — a trap
/// or epoch timeout leaves the guest (QuickJS) state poisoned and every later
/// call fails instantly (live incident 2026-07-14: one slow SSH call bricked
/// ssh-fleet until a core restart). `Plugin::reset` doesn't help: it only
/// clears kernel memory, not the trapped guest. Healing means dropping the
/// instance and building a fresh one from the same wasm + host wiring.
struct PluginCell {
    plugin: Plugin,
    /// Plugin id — config lookup + log labels for the healing path.
    name: String,
    /// For re-reading `plugins.<name>.config` when re-running `init`.
    plugins_dir: PathBuf,
    /// Rebuild a fresh instance: same wasm, host functions, shared slots,
    /// and call budget as the one it replaces.
    rebuild: Box<dyn Fn() -> anyhow::Result<Plugin> + Send + Sync>,
    /// Runtime counters shared with the catalog (see [`PluginRuntimeStats`]).
    stats: Arc<PluginRuntimeStats>,
}

impl PluginCell {
    /// Call the plugin's `handle` export; on failure rebuild the instance and
    /// re-run `init` (config is the only per-instance state core feeds a
    /// plugin) so the failure can't poison later calls. Returns the original
    /// error either way.
    fn call_handle(&mut self, input: String) -> Result<String, extism::Error> {
        let started = std::time::Instant::now();
        let result = self.plugin.call::<String, String>("handle", input);
        self.stats.record_call(started.elapsed(), result.is_err());
        if result.is_err() {
            match (self.rebuild)() {
                Ok(fresh) => {
                    self.plugin = fresh;
                    self.stats.record_rebuild();
                    let config = read_plugin_config(&self.plugins_dir, &self.name);
                    if let Err(e) = run_init(&mut self.plugin, config) {
                        warn!(
                            "Plugin '{}': re-init after instance rebuild failed: {e}",
                            self.name
                        );
                    } else {
                        info!("Plugin '{}': instance rebuilt after failed call", self.name);
                    }
                }
                Err(e) => {
                    warn!(
                        "Plugin '{}': rebuild after failed call failed: {e}",
                        self.name
                    );
                }
            }
        }
        result
    }
}

/// One pooled wasm instance of a plugin: the extism cell plus the trusted
/// context slots its host functions read. Slots are per-instance so two
/// concurrent calls land their contexts on different instances — a call only
/// ever sees the context of the dispatch that checked its instance out.
struct PluginInstance {
    cell: Mutex<PluginCell>,
    /// See [`super::host::InvocationContext`]; landed by `invoke_mcp_tool`.
    invocation: Arc<std::sync::RwLock<Option<super::host::InvocationContext>>>,
    /// See [`super::host::UserContext`]; landed by `serve_http_authed`,
    /// `dispatch_scoped`, and `dispatch_authed`.
    user: Arc<std::sync::RwLock<Option<super::host::UserContext>>>,
}

/// A pool of instances for one plugin's non-provider surface. Dispatch
/// checks an instance out, runs the wasm call on it (blocking pool), and
/// returns it on guard drop. The pool starts at one instance and grows on
/// contention up to `cap` — the manifest's `concurrency`, default 1, so a
/// plugin must opt in to concurrent calls (guest state is per-instance;
/// plugins doing read–modify–write against the store would race). The
/// `provider.*` family runs on its own dedicated instance, never the pool.
struct PluginPool {
    /// Idle instances. Invariant: `sem` permits == `idle.len()` — a permit
    /// is added only after a push, and a pop happens only after an acquire.
    idle: std::sync::Mutex<Vec<Arc<PluginInstance>>>,
    sem: Arc<tokio::sync::Semaphore>,
    /// Instances ever built (idle + checked out); grows monotonically to `cap`.
    total: std::sync::atomic::AtomicUsize,
    cap: usize,
    /// Build + `init` one more instance with its own context slots. Only
    /// called while the plugin is active (dispatch reaches the pool only
    /// then), so running `init` unconditionally is correct. Runs on a
    /// blocking thread.
    build: Arc<dyn Fn() -> anyhow::Result<PluginInstance> + Send + Sync>,
}

/// A checked-out instance; hands itself back to the pool on drop, so every
/// return path (including panics unwinding through the dispatch) checks in.
struct PooledInstance {
    pool: Arc<PluginPool>,
    inst: Option<Arc<PluginInstance>>,
}

impl PooledInstance {
    fn instance(&self) -> Arc<PluginInstance> {
        self.inst.clone().expect("instance present until drop")
    }
}

impl Drop for PooledInstance {
    fn drop(&mut self) {
        if let Some(inst) = self.inst.take() {
            self.pool.checkin(inst);
        }
    }
}

impl PluginPool {
    fn new(
        cap: usize,
        first: PluginInstance,
        build: Arc<dyn Fn() -> anyhow::Result<PluginInstance> + Send + Sync>,
    ) -> Arc<Self> {
        Arc::new(Self {
            idle: std::sync::Mutex::new(vec![Arc::new(first)]),
            sem: Arc::new(tokio::sync::Semaphore::new(1)),
            total: std::sync::atomic::AtomicUsize::new(1),
            cap: cap.max(1),
            build,
        })
    }

    /// Take an instance: an idle one when available, a freshly built one
    /// while under `cap`, otherwise wait for a check-in. Never fails — the
    /// first instance always exists, so waiting always terminates when the
    /// holder returns it (extism call timeouts bound how long that takes).
    async fn checkout(self: &Arc<Self>) -> PooledInstance {
        use std::sync::atomic::Ordering;
        if let Ok(permit) = self.sem.clone().try_acquire_owned() {
            permit.forget();
            let inst = self.pop_idle();
            return PooledInstance {
                pool: self.clone(),
                inst: Some(inst),
            };
        }
        // Contended: grow if the cap allows (reserve the slot first so two
        // racing checkouts can't both build past the cap).
        if self
            .total
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |t| {
                (t < self.cap).then_some(t + 1)
            })
            .is_ok()
        {
            let build = self.build.clone();
            match tokio::task::spawn_blocking(move || build()).await {
                Ok(Ok(inst)) => {
                    return PooledInstance {
                        pool: self.clone(),
                        inst: Some(Arc::new(inst)),
                    };
                }
                Ok(Err(e)) => {
                    warn!("plugin pool: building an extra instance failed: {e}");
                    self.total.fetch_sub(1, Ordering::SeqCst);
                }
                Err(e) => {
                    warn!("plugin pool: instance build task failed: {e}");
                    self.total.fetch_sub(1, Ordering::SeqCst);
                }
            }
            // Fall through: wait for an existing instance instead.
        }
        let permit = self
            .sem
            .clone()
            .acquire_owned()
            .await
            .expect("plugin pool semaphore never closes");
        permit.forget();
        let inst = self.pop_idle();
        PooledInstance {
            pool: self.clone(),
            inst: Some(inst),
        }
    }

    fn pop_idle(&self) -> Arc<PluginInstance> {
        self.idle
            .lock()
            .expect("plugin pool idle lock")
            .pop()
            .expect("a held permit implies an idle instance")
    }

    fn checkin(&self, inst: Arc<PluginInstance>) {
        self.idle.lock().expect("plugin pool idle lock").push(inst);
        self.sem.add_permits(1);
    }

    /// The instances currently idle — for `init`-on-approval and `shutdown`
    /// sweeps, which run when no dispatch is in flight.
    fn idle_snapshot(&self) -> Vec<Arc<PluginInstance>> {
        self.idle.lock().expect("plugin pool idle lock").clone()
    }
}

/// Check an instance out of `pool` and run `f` against it on a blocking-pool
/// thread. Wasm calls burn real CPU (QuickJS) and host functions may
/// legitimately block (process exec, sync locks); on an async worker that
/// starves the runtime — and blocking-only APIs panic outright (live
/// incident 2026-07-31: an env-var `blocking_lock` inside diff-viewer's exec
/// host call panicked on a runtime worker and poisoned the extism instance
/// lock, wedging the plugin). `f` gets the instance too, so context landing
/// targets the checked-out instance's own slots. Provider dispatches
/// (`provider.send` & co) keep their own spawn_blocking shape with custom
/// budgets on the dedicated provider cell; every other hook dispatch funnels
/// through here.
async fn with_instance_blocking<F>(pool: Arc<PluginPool>, f: F) -> Result<String, extism::Error>
where
    F: FnOnce(&PluginInstance, &mut PluginCell) -> Result<String, extism::Error> + Send + 'static,
{
    let pooled = pool.checkout().await;
    let inst = pooled.instance();
    let result = tokio::task::spawn_blocking(move || {
        let mut guard = inst.cell.blocking_lock();
        f(&inst, &mut guard)
    })
    .await
    .unwrap_or_else(|e| Err(extism::Error::msg(format!("plugin call task failed: {e}"))));
    drop(pooled);
    result
}
/// Process-global plugin manager for fire-and-forget notification hooks.
///
/// Set once from `main.rs` after the `PluginManager` is built; sites that
/// don't hold an `Arc<PluginManager>` (e.g. `emit_event`) call [`notify`]
/// which no-ops when the global is unset (tests, watchdog).
static NOTIFY_GLOBAL: std::sync::OnceLock<Arc<PluginManager>> = std::sync::OnceLock::new();

/// Register the process-wide plugin manager for [`notify`]. Called once from
/// `main.rs` after the manager is created.
pub fn set_notify_global(mgr: Arc<PluginManager>) {
    let _ = NOTIFY_GLOBAL.set(mgr);
}

/// Fire a notification hook on the global plugin manager. No-op when the
/// global has not been set (tests, watchdog). The dispatch is
/// fire-and-forget: this function returns immediately and plugin work runs
/// in a background `tokio::spawn` task.
pub fn notify(hook: &str, payload: serde_json::Value) {
    if let Some(mgr) = NOTIFY_GLOBAL.get() {
        mgr.dispatch_notify(hook, payload);
    }
}

/// Manages all loaded plugins and dispatches hook calls.
pub struct PluginManager {
    plugins: Arc<Mutex<Vec<LoadedPlugin>>>,
    plugins_dir: PathBuf,
    /// Live `Db` handle threaded into every loaded plugin's data-access host
    /// functions (`src/plugin/host.rs`). `None` for `empty()` managers, which
    /// never load plugins and so never need it.
    db: Option<Db>,
    /// Late-bound bridge to live-application capabilities (agent dispatch),
    /// shared into every plugin's host functions and set once by `main.rs`
    /// after `AppState` exists (see [`PluginManager::set_live_host`]). `None`
    /// until then, so the live host functions refuse rather than act — and
    /// always `None` for `empty()`/headless managers.
    live: Arc<std::sync::RwLock<Option<Arc<dyn super::host::LiveHost>>>>,
    /// Shared host-side state of in-flight plugin-provider turns; wired into
    /// every plugin's provider host functions and into each
    /// [`crate::provider::plugin_provider::PluginProviderAdapter`] this
    /// manager registers.
    provider_runtime: Arc<crate::provider::plugin_provider::PluginProviderRuntime>,
    /// Late-bound registry plugin providers are applied to (see
    /// [`PluginManager::set_provider_registry`]). `Weak` because the registry
    /// (via a registered adapter) holds an `Arc` back to this manager. Shared
    /// (`Arc`) into every plugin's host functions — `peckboard_list_models`
    /// reads this same slot, so a registry bound after plugin load is seen.
    provider_registry: super::host::ProviderRegistrySlot,
    /// `Weak` self-reference, bound with the registry — lets
    /// `sync_plugin_providers` hand each adapter the `Arc<PluginManager>` it
    /// dispatches through while callers only hold `&PluginManager`.
    self_weak: std::sync::RwLock<Option<std::sync::Weak<PluginManager>>>,
    /// provider id → owning plugin id, for every provider this manager has
    /// registered — what `sync_plugin_providers` reconciles against.
    plugin_providers: Mutex<HashMap<String, String>>,
    /// Per-call budget for `provider.send` dispatches; also the floor for a
    /// provider plugin's extism instance timeout (set at load).
    provider_send_timeout: Duration,
    /// Ceiling applied to a manifest-declared `call_timeout_secs` (default
    /// [`MAX_CALL_TIMEOUT`]). Tests shrink it to provoke real epoch-timeout
    /// traps in seconds instead of minutes.
    max_call_timeout: Duration,
}

impl PluginManager {
    /// Create a new plugin manager. Does not load plugins yet. The `db`
    /// handle backs the data-access host functions exposed to plugins.
    pub fn new(data_dir: &Path, db: Db) -> Self {
        PluginManager {
            plugins: Arc::new(Mutex::new(Vec::new())),
            plugins_dir: data_dir.join("plugins"),
            db: Some(db),
            live: Arc::new(std::sync::RwLock::new(None)),
            provider_runtime: Arc::new(
                crate::provider::plugin_provider::PluginProviderRuntime::new(),
            ),
            provider_registry: Arc::new(std::sync::RwLock::new(None)),
            self_weak: std::sync::RwLock::new(None),
            plugin_providers: Mutex::new(HashMap::new()),
            provider_send_timeout: DEFAULT_PROVIDER_SEND_TIMEOUT,
            max_call_timeout: MAX_CALL_TIMEOUT,
        }
    }

    /// The app data dir — `plugins_dir` is `<data_dir>/plugins`; some host
    /// functions (browser-run recordings, the SSH vault key file) need the
    /// data dir itself.
    pub(crate) fn data_dir(&self) -> PathBuf {
        self.plugins_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.plugins_dir.clone())
    }

    /// Shared host-side turn runtime crate providers and WASM adapters both
    /// drive. One instance per manager so cancel/interrupt key off session id.
    pub fn provider_runtime(&self) -> Arc<crate::provider::plugin_provider::PluginProviderRuntime> {
        self.provider_runtime.clone()
    }

    /// Override the `provider.send` per-call budget (default 300s). Must be
    /// called before `load_all`: the budget is baked into each provider
    /// plugin's extism instance timeout at load time.
    pub fn with_provider_send_timeout(mut self, timeout: Duration) -> Self {
        self.provider_send_timeout = timeout.max(CALL_TIMEOUT);
        self
    }

    /// Override the ceiling for a manifest-declared `call_timeout_secs`
    /// (default 610s). Must be called before `load_all`: the clamped budget
    /// is baked into each plugin's extism instance timeout at load time.
    /// Primarily a test hook — a tiny ceiling makes a hung call trap fast.
    pub fn with_max_call_timeout(mut self, ceiling: Duration) -> Self {
        self.max_call_timeout = ceiling.max(CALL_TIMEOUT);
        self
    }

    /// Bind the provider registry that `sync_plugin_providers` applies
    /// plugin-registered providers to. Called once from `main.rs` alongside
    /// `set_live_host`. Both sides are stored weakly: a registered adapter
    /// holds an `Arc` back to this manager, so strong references here would
    /// cycle.
    pub fn set_provider_registry(
        self: &Arc<Self>,
        registry: &Arc<crate::provider::registry::ProviderRegistry>,
    ) {
        if let Ok(mut guard) = self.provider_registry.write() {
            *guard = Some(Arc::downgrade(registry));
        }
        if let Ok(mut guard) = self.self_weak.write() {
            *guard = Some(Arc::downgrade(self));
        }
    }
    /// The registry bound by [`PluginManager::set_provider_registry`], if any.
    /// Used by `peckboard_provider_invoke_mcp` so MCP tools that need the
    /// catalog (`list_models`, spawn-subagent) work during a plugin turn.
    pub(crate) fn bound_provider_registry(
        &self,
    ) -> Option<Arc<crate::provider::registry::ProviderRegistry>> {
        self.provider_registry
            .read()
            .ok()
            .and_then(|g| g.clone())
            .and_then(|w| w.upgrade())
    }

    /// The late-bound [`super::host::LiveHost`], once `set_live_host` has
    /// run. Crate providers pass it to the store impls so their writes
    /// announce `plugin-data` frames exactly like the WASM store host fns.
    pub(crate) fn live_host(&self) -> Option<Arc<dyn super::host::LiveHost>> {
        self.live.read().ok().and_then(|g| g.clone())
    }

    /// Bind the live-application bridge used by the agent-dispatch host
    /// functions. Called once from `main.rs` after `AppState` is built; every
    /// already-loaded and future plugin sees it (the slot is shared). Idempotent
    /// — a later call replaces the binding.
    pub fn set_live_host(&self, live: Arc<dyn super::host::LiveHost>) {
        if let Ok(mut guard) = self.live.write() {
            *guard = Some(live);
        }
    }

    /// A plugin manager that hosts no plugins and never loads any. Dispatch is
    /// always a no-op, so this is the right default for components that take a
    /// `PluginManager` for uniformity but never host plugins (the watchdog's
    /// throwaway `SessionManager`, tests). The real manager comes from
    /// `AppState` via `SessionManager::with_plugins`.
    pub fn empty() -> Self {
        PluginManager {
            plugins: Arc::new(Mutex::new(Vec::new())),
            plugins_dir: PathBuf::new(),
            db: None,
            live: Arc::new(std::sync::RwLock::new(None)),
            provider_runtime: Arc::new(
                crate::provider::plugin_provider::PluginProviderRuntime::new(),
            ),
            provider_registry: Arc::new(std::sync::RwLock::new(None)),
            self_weak: std::sync::RwLock::new(None),
            plugin_providers: Mutex::new(HashMap::new()),
            provider_send_timeout: DEFAULT_PROVIDER_SEND_TIMEOUT,
            max_call_timeout: MAX_CALL_TIMEOUT,
        }
    }

    /// Scan the plugins directory and load all .wasm files.
    pub async fn load_all(&self) -> anyhow::Result<()> {
        std::fs::create_dir_all(&self.plugins_dir)?;
        self.extract_first_party_plugins()?;

        let entries = std::fs::read_dir(&self.plugins_dir)?;
        let mut plugins = self.plugins.lock().await;

        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.extension().map_or(false, |e| e == "wasm") {
                if let Some(id) = crate_owned_wasm_id(&path) {
                    info!(
                        "Skipping plugin file {}: '{id}' is a built-in provider now",
                        path.display()
                    );
                    continue;
                }
                match self.load_plugin(&path) {
                    Ok(loaded) => {
                        info!(
                            "Loaded plugin '{}' with {} hooks",
                            loaded.name,
                            loaded.manifest.hooks.len()
                        );
                        plugins.push(loaded);
                    }
                    Err(e) => {
                        error!("Failed to load plugin {}: {e}", path.display());
                    }
                }
            }
        }

        info!("Loaded {} plugin(s)", plugins.len());
        drop(plugins);
        self.approve_first_party().await;
        Ok(())
    }

    /// Write the first-party provider `.wasm` files into the plugins dir,
    /// overwriting whatever was there so a binary upgrade refreshes them.
    fn extract_first_party_plugins(&self) -> anyhow::Result<()> {
        for name in FirstPartyWasm::iter() {
            let Some(file) = FirstPartyWasm::get(name.as_ref()) else {
                continue;
            };
            if !name.ends_with(".wasm") {
                continue;
            }
            let stem = name.trim_end_matches(".wasm");
            if crate::plugin::crates::is_crate_provider_id(stem) {
                continue;
            }
            let dest = self.plugins_dir.join(name.as_ref());
            std::fs::write(&dest, file.data.as_ref())?;
        }
        Ok(())
    }

    /// Auto-approve first-party provider plugins so they register models
    /// without an operator click. Same grant they had as compiled-in
    /// builtins.
    async fn approve_first_party(&self) {
        for id in FIRST_PARTY_PLUGIN_IDS {
            if crate::plugin::crates::is_crate_provider_id(id) {
                continue;
            }
            match self.decide(id, true).await {
                Ok(Some(_)) => info!("First-party provider plugin '{id}' approved"),
                Ok(None) => warn!("First-party provider plugin '{id}' was not loaded"),
                Err(e) => warn!("First-party provider plugin '{id}' approve failed: {e}"),
            }
        }
    }
    /// Load a single plugin from a .wasm file.
    fn load_plugin(&self, path: &Path) -> anyhow::Result<LoadedPlugin> {
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();
        self.load_plugin_from(name, Wasm::file(path))
    }

    /// Load a plugin from any [`Wasm`] source (a file at startup, or
    /// freshly-downloaded bytes at install time). `name` is the plugin id
    /// (its `.wasm` file stem) — host-function namespacing, config lookup,
    /// and approval are all keyed by it.
    fn load_plugin_from(&self, name: String, wasm: Wasm) -> anyhow::Result<LoadedPlugin> {
        // Wire the data-access host functions into the plugin so it can read
        // and write Peckboard data through the sandbox. `empty()` managers have
        // no `Db` and never reach here, so they register nothing.
        //
        // The granted-permission set is shared with the host functions (which
        // gate on it) but populated only after we parse the manifest below —
        // host functions are wired before the manifest is known. It stays
        // empty (so gated functions deny) until then; since a plugin can't run
        // any code before `init`/`handle`, and those run only after approval,
        // the set always reflects the declared permissions when a host
        // function actually executes.
        let granted_permissions: Arc<std::sync::RwLock<std::collections::HashSet<String>>> =
            Arc::new(std::sync::RwLock::new(std::collections::HashSet::new()));
        // Trusted-context slots for the FIRST pooled instance. Every extra
        // pooled instance — and the dedicated provider instance — gets its
        // own pair (see `PluginInstance`), so concurrent calls never share
        // context state.
        let invocation: Arc<std::sync::RwLock<Option<super::host::InvocationContext>>> =
            Arc::new(std::sync::RwLock::new(None));
        let user: Arc<std::sync::RwLock<Option<super::host::UserContext>>> =
            Arc::new(std::sync::RwLock::new(None));
        // Staging slot `peckboard_register_provider` writes into; applied by
        // `sync_plugin_providers` after a `provider.register` dispatch.
        // Shared plugin-wide: registration is idempotent per plugin.
        let pending_provider: PendingProviderSlot = Arc::new(std::sync::RwLock::new(None));

        // Building the sandboxed instance is repeatable AND parameterized by
        // context slots: the manifest export may declare a larger
        // `call_timeout_secs` (Extism pins the call timeout at construction),
        // a failed call heals by rebuilding the instance in place (see
        // `PluginCell`), and every pooled instance carries its OWN
        // invocation/user slots so concurrent calls can't clobber each
        // other's trusted context. The closure owns clones of everything else
        // it needs; the permission set is shared plugin-wide by Arc, so a
        // rebuilt or extra instance reads the same grant.
        let build_plugin: Arc<InstanceBuilder> = {
            let wasm = wasm;
            let db = self.db.clone();
            let name = name.clone();
            let granted_permissions = granted_permissions.clone();
            let live = self.live.clone();
            let data_dir = self.data_dir();
            let provider_runtime = self.provider_runtime.clone();
            let provider_registry = self.provider_registry.clone();
            let pending_provider = pending_provider.clone();
            Arc::new(
                move |call_timeout: Duration, invocation, user| -> anyhow::Result<Plugin> {
                    let manifest = ExtismManifest::new([wasm.clone()])
                        .with_timeout(call_timeout)
                        .with_memory_max(MEMORY_LIMIT_PAGES);
                    let functions = match &db {
                        // `name` is the plugin's id (its `.wasm` file stem), the same id
                        // its `plugin_settings` rows are keyed by — so the self-storage
                        // host functions stay scoped to this plugin's own namespace.
                        Some(db) => super::host::host_functions(
                            db,
                            &name,
                            granted_permissions.clone(),
                            invocation.clone(),
                            live.clone(),
                            user.clone(),
                            data_dir.clone(),
                            provider_runtime.clone(),
                            pending_provider.clone(),
                            provider_registry.clone(),
                        ),
                        None => Vec::new(),
                    };
                    // Shrink wasmtime's per-memory address-space reservation from the 4 GiB
                    // default down to our growth cap (see `MEMORY_RESERVATION_BYTES`). Built
                    // via `PluginBuilder` so we can hand wasmtime a custom `Config`;
                    // `Plugin::new(manifest, functions, true)` is just this chain without the
                    // config override.
                    let mut wasmtime_config = wasmtime::Config::new();
                    wasmtime_config.memory_reservation(MEMORY_RESERVATION_BYTES);
                    PluginBuilder::new(manifest)
                        .with_functions(functions)
                        .with_wasi(true)
                        .with_wasmtime_config(wasmtime_config)
                        .build()
                        .map_err(Into::into)
                },
            )
        };
        let mut plugin = build_plugin(CALL_TIMEOUT, invocation.clone(), user.clone())?;
        // Call manifest export to get hook declarations.
        let manifest_json = plugin.call::<&str, String>("manifest", "")?;
        let plugin_manifest: PluginManifest = serde_json::from_str(&manifest_json)?;

        // Required identity metadata must be present AND non-empty: serde
        // already rejects a missing field, but a blank string would slip
        // through and render an anonymous plugin card, so reject those too.
        for (field, value) in [
            ("description", &plugin_manifest.description),
            ("version", &plugin_manifest.version),
            ("repository", &plugin_manifest.repository),
        ] {
            if value.trim().is_empty() {
                return Err(anyhow::anyhow!(
                    "plugin '{name}' manifest is missing required field '{field}'",
                ));
            }
        }

        // Reject plugins that try to hook anything outside the
        // allowlist. Otherwise an attacker who can drop a `.wasm` file
        // into the plugins dir could intercept arbitrary internal
        // dispatches.
        if let Some(bad) = plugin_manifest
            .hooks
            .iter()
            .find(|h| !ALLOWED_HOOKS.contains(&h.as_str()))
        {
            return Err(anyhow::anyhow!(
                "plugin '{name}' declares unknown hook '{bad}'; \
                 see ALLOWED_HOOKS in src/plugin/manager.rs",
            ));
        }

        // Reject permissions outside the pinned allowlist — same rationale as
        // the hook allowlist: only capabilities core has a designed gate for
        // can ever be requested, let alone granted.
        if let Some(bad) = plugin_manifest
            .permissions
            .iter()
            .find(|p| !ALLOWED_PERMISSIONS.contains(&p.as_str()))
        {
            return Err(anyhow::anyhow!(
                "plugin '{name}' requests unknown permission '{bad}'; \
                 see ALLOWED_PERMISSIONS in src/plugin/manager.rs",
            ));
        }

        // Now that the (validated) permission set is known, hand it to the
        // host functions, which gate on it. Safe to populate before approval:
        // gated functions only run during `init`/`handle`, which run only once
        // approved — and approval grants exactly this set.
        if let Ok(mut guard) = granted_permissions.write() {
            *guard = plugin_manifest.permissions.iter().cloned().collect();
        }

        validate_mcp_tools(&name, &plugin_manifest)?;
        validate_settings(&name, &plugin_manifest)?;

        // A plugin contributing sidebar / project / session / folder items must
        // hold `contribute_sidebar`; per-item path validity is enforced when the
        // catalog is built (`sidebar_items()` / `scoped_items()`), mirroring
        // `ui_panels()`.
        if (!plugin_manifest.sidebar_items.is_empty()
            || !plugin_manifest.project_items.is_empty()
            || !plugin_manifest.session_items.is_empty()
            || !plugin_manifest.folder_items.is_empty())
            && !plugin_manifest
                .permissions
                .iter()
                .any(|p| p == "contribute_sidebar")
        {
            return Err(anyhow::anyhow!(
                "plugin '{name}' declares sidebar/project/session/folder items but not \
                 the 'contribute_sidebar' permission",
            ));
        }

        // Authenticated UI routes act under the logged-in user's authority, so
        // they require both the `user_authority` permission AND the
        // `http.request.authed` hook (the dispatch path that serves them).
        if !plugin_manifest.ui_routes.is_empty() {
            if !plugin_manifest
                .permissions
                .iter()
                .any(|p| p == "user_authority")
            {
                return Err(anyhow::anyhow!(
                    "plugin '{name}' declares ui_routes but not the \
                     'user_authority' permission",
                ));
            }
            if !plugin_manifest.hooks.iter().any(|h| h == HTTP_AUTHED_HOOK) {
                return Err(anyhow::anyhow!(
                    "plugin '{name}' declares ui_routes but not the \
                     '{HTTP_AUTHED_HOOK}' hook",
                ));
            }
        }

        // A provider plugin needs all three legs to function: the register
        // hook (so core asks it for its catalog), the send hook (so turns can
        // be dispatched), and the `register_provider` permission (which gates
        // the provider host functions). Require them together so a
        // half-declared provider fails at load, not silently at runtime.
        if plugin_manifest
            .hooks
            .iter()
            .any(|h| h == PROVIDER_REGISTER_HOOK)
        {
            if !plugin_manifest
                .permissions
                .iter()
                .any(|p| p == "register_provider")
            {
                return Err(anyhow::anyhow!(
                    "plugin '{name}' declares {PROVIDER_REGISTER_HOOK} but not the \
                     'register_provider' permission",
                ));
            }
            if !plugin_manifest
                .hooks
                .iter()
                .any(|h| h == PROVIDER_SEND_HOOK)
            {
                return Err(anyhow::anyhow!(
                    "plugin '{name}' declares {PROVIDER_REGISTER_HOOK} but not the \
                     '{PROVIDER_SEND_HOOK}' hook",
                ));
            }
        }

        // `provider.models` and `provider.interrupt` only mean anything on a
        // plugin that actually registers a provider — core dispatches them to
        // the owner of a registered provider, so a plugin declaring one
        // without the register hook has silently dead code.
        for optional in [PROVIDER_MODELS_HOOK, PROVIDER_INTERRUPT_HOOK] {
            if plugin_manifest.hooks.iter().any(|h| h == optional)
                && !plugin_manifest
                    .hooks
                    .iter()
                    .any(|h| h == PROVIDER_REGISTER_HOOK)
            {
                return Err(anyhow::anyhow!(
                    "plugin '{name}' declares {optional} but not the \
                     '{PROVIDER_REGISTER_HOOK}' hook",
                ));
            }
        }

        // Resolve the per-call budget. A plugin may declare a larger budget
        // than the 15 s default for slow host-side tool work (see
        // `PluginManifest::call_timeout_secs`); extism fixes the timeout at
        // construction, so rebuild the instance with the clamped budget when
        // one was declared. Not part of the approval grant: a timeout is not
        // a capability — the ceiling bounds it. (`provider.send` runs on a
        // dedicated second instance with the provider budget, built below —
        // the main instance keeps the ordinary clamp.)
        let call_timeout = plugin_manifest
            .call_timeout_secs
            .map(|s| Duration::from_secs(s).clamp(CALL_TIMEOUT, self.max_call_timeout))
            .unwrap_or(CALL_TIMEOUT);
        if call_timeout != CALL_TIMEOUT {
            plugin = build_plugin(call_timeout, invocation.clone(), user.clone())?;
        }
        // Resolve the operator's stored approval for this exact hook set —
        // a missing decision, or one made against a different hook set,
        // leaves it `Pending`, not active.
        let hooks_canonical = canonical_grant(&plugin_manifest.hooks, &plugin_manifest.permissions);
        let stored = self
            .db
            .as_ref()
            .and_then(|db| match db.get_plugin_approval_blocking(&name) {
                Ok(row) => row,
                Err(e) => {
                    warn!("Plugin '{name}' approval lookup failed: {e}");
                    None
                }
            });
        let approval = resolve_approval(stored.as_ref(), &hooks_canonical);

        // Run `init` only for an already-approved plugin. Deferring it for
        // pending/denied plugins is what makes them truly inert: an
        // unapproved plugin never executes code that could touch host
        // functions. (Approval later runs `init` via `decide`.) `init`
        // gets this plugin's `plugins.<stem>.config` block, or `{}` when
        // there is none; core forwards it opaquely.
        let mut init_error = None;
        if approval == ApprovalState::Approved {
            let init_config = read_plugin_config(&self.plugins_dir, &name);
            if let Err(e) = run_init(&mut plugin, init_config) {
                warn!("Plugin '{name}' init failed: {e}");
                init_error = Some(e);
            }
        } else {
            info!("Plugin '{name}' loaded but inert — awaiting hook approval");
        }

        // One stats cell for the plugin's whole life — shared by the instance
        // (which records calls) and the catalog entry (which snapshots it).
        let stats = Arc::new(PluginRuntimeStats::default());
        let wasm_bytes = std::fs::metadata(self.plugins_dir.join(format!("{name}.wasm")))
            .map(|m| m.len())
            .unwrap_or(0);
        let cell = {
            let rebuild = build_plugin.clone();
            let (inv, usr) = (invocation.clone(), user.clone());
            PluginCell {
                plugin,
                name: name.clone(),
                plugins_dir: self.plugins_dir.clone(),
                rebuild: Box::new(move || rebuild(call_timeout, inv.clone(), usr.clone())),
                stats: stats.clone(),
            }
        };
        let first_instance = PluginInstance {
            cell: Mutex::new(cell),
            invocation,
            user,
        };
        // How many calls may run concurrently — the manifest's opt-in,
        // clamped. Default 1: calls serialize, exactly the pre-pool
        // behaviour every plugin was written against.
        let concurrency = plugin_manifest
            .concurrency
            .unwrap_or(1)
            .clamp(1, MAX_PLUGIN_CONCURRENCY) as usize;
        // Builder for extra pooled instances: fresh context slots, same
        // wiring, and `init` run at build — the pool only grows while the
        // plugin is active, which implies approved + successfully
        // initialized.
        let pool_build: Arc<dyn Fn() -> anyhow::Result<PluginInstance> + Send + Sync> = {
            let build_plugin = build_plugin.clone();
            let name = name.clone();
            let plugins_dir = self.plugins_dir.clone();
            let stats = stats.clone();
            Arc::new(move || {
                let invocation: Arc<std::sync::RwLock<Option<super::host::InvocationContext>>> =
                    Arc::new(std::sync::RwLock::new(None));
                let user: Arc<std::sync::RwLock<Option<super::host::UserContext>>> =
                    Arc::new(std::sync::RwLock::new(None));
                let mut plugin = build_plugin(call_timeout, invocation.clone(), user.clone())?;
                let config = read_plugin_config(&plugins_dir, &name);
                run_init(&mut plugin, config)
                    .map_err(|e| anyhow::anyhow!("init on pooled instance failed: {e}"))?;
                let rebuild: Box<dyn Fn() -> anyhow::Result<Plugin> + Send + Sync> = {
                    let build_plugin = build_plugin.clone();
                    let (inv, usr) = (invocation.clone(), user.clone());
                    Box::new(move || build_plugin(call_timeout, inv.clone(), usr.clone()))
                };
                Ok(PluginInstance {
                    cell: Mutex::new(PluginCell {
                        plugin,
                        name: name.clone(),
                        plugins_dir: plugins_dir.clone(),
                        rebuild,
                        stats: stats.clone(),
                    }),
                    invocation,
                    user,
                })
            })
        };
        let pool = PluginPool::new(concurrency, first_instance, pool_build);
        // Provider plugins get a dedicated instance for the `provider.*`
        // hook family (send/register/models/interrupt), with the
        // provider-send budget — NEVER pooled: one turn at a time per
        // plugin, and `provider.interrupt`'s semantics (it lands once the
        // in-flight send returns) depend on that. Shares the plugin's stats
        // cell; its context slots are its own and stay empty (provider hooks
        // land no user/invocation context).
        let provider_plugin = if plugin_manifest
            .hooks
            .iter()
            .any(|h| h == PROVIDER_SEND_HOOK)
        {
            let provider_timeout = call_timeout.max(self.provider_send_timeout);
            let p_invocation: Arc<std::sync::RwLock<Option<super::host::InvocationContext>>> =
                Arc::new(std::sync::RwLock::new(None));
            let p_user: Arc<std::sync::RwLock<Option<super::host::UserContext>>> =
                Arc::new(std::sync::RwLock::new(None));
            let mut provider_instance =
                build_plugin(provider_timeout, p_invocation.clone(), p_user.clone())?;
            if approval == ApprovalState::Approved && init_error.is_none() {
                let init_config = read_plugin_config(&self.plugins_dir, &name);
                if let Err(e) = run_init(&mut provider_instance, init_config) {
                    warn!("Plugin '{name}' provider-instance init failed: {e}");
                    init_error = Some(e);
                }
            }
            let rebuild = build_plugin.clone();
            Some(Arc::new(Mutex::new(PluginCell {
                plugin: provider_instance,
                name: name.clone(),
                plugins_dir: self.plugins_dir.clone(),
                rebuild: Box::new(move || {
                    rebuild(provider_timeout, p_invocation.clone(), p_user.clone())
                }),
                stats: stats.clone(),
            })))
        } else {
            None
        };
        Ok(LoadedPlugin {
            name,
            manifest: plugin_manifest,
            pool,
            hooks_canonical,
            approval,
            provider_plugin,
            init_error,
            pending_provider,
            stats,
            wasm_bytes,
        })
    }

    /// Dispatch a hook to all registered plugins.
    ///
    /// Plugins are called in load order. If any plugin cancels, dispatch stops.
    /// If a plugin modifies the payload, the modified version is passed to the next.
    ///
    /// Acquires the outer `plugins` lock only long enough to find which
    /// plugins handle this hook and clone their per-plugin Arc<Mutex<Plugin>>,
    /// then releases it. Per-plugin work happens under each plugin's own
    /// mutex, so two dispatches for different hooks (or the same hook
    /// against disjoint plugin sets) don't serialise on a single
    /// PluginManager-wide lock — important because each `plugin.call`
    /// can take up to its call timeout (15 s default; a manifest may raise it
    /// via `call_timeout_secs`, clamped to `MAX_CALL_TIMEOUT`).
    pub async fn dispatch(&self, hook: &str, payload: serde_json::Value) -> HookResult {
        let targets: Vec<(String, Arc<PluginPool>)> = {
            let plugins = self.plugins.lock().await;
            plugins
                .iter()
                .filter(|p| p.is_active() && p.manifest.hooks.contains(&hook.to_string()))
                .map(|p| (p.name.clone(), p.pool.clone()))
                .collect()
        };

        let mut current_payload = payload;
        for (name, pool) in targets {
            let call_input = serde_json::json!({
                "hook": hook,
                "payload": current_payload,
            });

            let input = call_input.to_string();
            let result =
                with_instance_blocking(pool, move |_inst, cell| cell.call_handle(input)).await;

            match result {
                Ok(output) => match serde_json::from_str::<Verdict>(&output) {
                    Ok(Verdict::Allow { payload }) => {
                        if let Some(modified) = payload {
                            current_payload = modified;
                        }
                    }
                    Ok(Verdict::Cancel { reason, data }) => {
                        info!("Plugin '{name}' cancelled hook '{hook}': {reason}");
                        return HookResult::Cancelled {
                            plugin: name,
                            reason,
                            data,
                        };
                    }
                    Ok(Verdict::Skip) => {
                        // No opinion, continue to next plugin
                    }
                    Ok(Verdict::Defer { .. }) => {
                        warn!(
                            "Plugin '{name}' returned an unexpected defer verdict for hook '{hook}'; treating as skip"
                        );
                    }
                    Err(e) => {
                        warn!("Plugin '{name}' returned invalid verdict for hook '{hook}': {e}");
                        // Treat parse errors as skip
                    }
                },
                Err(e) => {
                    warn!("Plugin '{name}' failed on hook '{hook}': {e}");
                    // Plugin failure doesn't block the operation
                }
            }
        }

        HookResult::Allowed(current_payload)
    }

    /// Dispatch a cancellable/modifying hook under the authority of an
    /// authenticated user, scoped to a session — the same trusted
    /// [`super::host::UserContext`] an authed session-page request gets.
    /// Combines [`dispatch`](Self::dispatch)'s verdict handling with
    /// [`dispatch_authed`](Self::dispatch_authed)'s context landing: for the
    /// span of each plugin's `handle` call the scoped host functions may act
    /// on the user's behalf inside `folder_id` / `project_id` /
    /// `session_id` (gated by the `user_authority` permission). Used by the
    /// `session.message.before` pre-dispatch hook so a plugin can create and
    /// dispatch helper sessions in the caller's folder while deciding its
    /// verdict.
    pub async fn dispatch_scoped(
        &self,
        hook: &str,
        user_id: &str,
        folder_id: Option<String>,
        project_id: Option<String>,
        session_id: Option<String>,
        payload: serde_json::Value,
    ) -> HookResult {
        let targets: Vec<(String, Arc<PluginPool>)> = {
            let plugins = self.plugins.lock().await;
            plugins
                .iter()
                .filter(|p| p.is_active() && p.manifest.hooks.iter().any(|h| h == hook))
                .map(|p| (p.name.clone(), p.pool.clone()))
                .collect()
        };

        let mut current_payload = payload;
        for (name, pool) in targets {
            let call_input = serde_json::json!({
                "hook": hook,
                "payload": current_payload,
            });
            let input = call_input.to_string();
            // Land the trusted user context on the checked-out instance's own
            // slot only while the call holds it, then clear it before the
            // instance returns to the pool — so no other dispatch can ever
            // observe this call's context.
            let ctx = super::host::UserContext {
                user_id: user_id.to_string(),
                folder_id: folder_id.clone(),
                project_id: project_id.clone(),
                session_id: session_id.clone(),
            };
            let result = with_instance_blocking(pool, move |inst, cell| {
                if let Ok(mut s) = inst.user.write() {
                    *s = Some(ctx);
                }
                let out = cell.call_handle(input);
                if let Ok(mut s) = inst.user.write() {
                    *s = None;
                }
                out
            })
            .await;
            match result {
                Ok(output) => match serde_json::from_str::<Verdict>(&output) {
                    Ok(Verdict::Allow { payload }) => {
                        if let Some(modified) = payload {
                            current_payload = modified;
                        }
                    }
                    Ok(Verdict::Cancel { reason, data }) => {
                        info!("Plugin '{name}' cancelled hook '{hook}': {reason}");
                        return HookResult::Cancelled {
                            plugin: name,
                            reason,
                            data,
                        };
                    }
                    Ok(Verdict::Skip) => {}
                    Ok(Verdict::Defer { .. }) => {
                        warn!(
                            "Plugin '{name}' returned an unexpected defer verdict for hook '{hook}'; treating as skip"
                        );
                    }
                    Err(e) => {
                        warn!("Plugin '{name}' returned invalid verdict for hook '{hook}': {e}");
                    }
                },
                Err(e) => {
                    warn!("Plugin '{name}' failed on hook '{hook}': {e}");
                }
            }
        }

        HookResult::Allowed(current_payload)
    }
    /// Fire a **notification** hook under the authority of an authenticated
    /// user. Unlike [`dispatch`], this lands a trusted [`super::host::UserContext`]
    /// for the duration of each plugin's `handle` call (exactly as
    /// [`serve_http_authed`] does), so the handler may call the scoped host
    /// functions on the user's behalf — gated by the `user_authority`
    /// permission. The verdict is ignored: the triggering operation has already
    /// happened, so a plugin cannot cancel it; it can only react (e.g. feed a
    /// Q&A to its question expert on [`super::hooks::USER_ANSWER_HOOK`]). Plugin
    /// failures are logged and never propagate to the caller.
    ///
    /// [`serve_http_authed`]: PluginManager::serve_http_authed
    pub async fn dispatch_authed(&self, hook: &str, user_id: &str, payload: serde_json::Value) {
        let targets: Vec<(String, Arc<PluginPool>)> = {
            let plugins = self.plugins.lock().await;
            plugins
                .iter()
                .filter(|p| p.is_active() && p.manifest.hooks.iter().any(|h| h == hook))
                .map(|p| (p.name.clone(), p.pool.clone()))
                .collect()
        };

        let call_input = serde_json::json!({ "hook": hook, "payload": payload }).to_string();
        for (name, pool) in targets {
            let input = call_input.clone();
            // Land the trusted user context on the checked-out instance's own
            // slot only while the call holds it (a notification carries no
            // request scope), then clear it before the instance returns to
            // the pool.
            let ctx = super::host::UserContext {
                user_id: user_id.to_string(),
                folder_id: None,
                project_id: None,
                session_id: None,
            };
            let result = with_instance_blocking(pool, move |inst, cell| {
                if let Ok(mut s) = inst.user.write() {
                    *s = Some(ctx);
                }
                let out = cell.call_handle(input);
                if let Ok(mut s) = inst.user.write() {
                    *s = None;
                }
                out
            })
            .await;
            if let Err(e) = result {
                warn!("Plugin '{name}' failed on authed hook '{hook}': {e}");
            }
        }
    }

    /// Fire a **notification** hook with no user-authority context and no
    /// cancel semantics. Modeled on [`dispatch_authed`] but lighter:
    /// payloads are never threaded between plugins, verdicts are ignored,
    /// and the caller **never waits** — the entire dispatch is wrapped in
    /// `tokio::spawn` so it runs concurrently with the caller's work.
    ///
    /// Use this for lifecycle events (card step changes, agent completion,
    /// project pause, …) where the triggering operation has already
    /// committed and a plugin can only react, not cancel.
    ///
    /// [`dispatch_authed`]: PluginManager::dispatch_authed
    pub fn dispatch_notify(&self, hook: &str, payload: serde_json::Value) {
        let plugins_ref = self.plugins.clone();
        let hook = hook.to_string();
        let call_input = serde_json::json!({ "hook": hook, "payload": payload }).to_string();
        tokio::spawn(async move {
            let targets: Vec<(String, Arc<PluginPool>)> = {
                let plugins = plugins_ref.lock().await;
                plugins
                    .iter()
                    .filter(|p| p.is_active() && p.manifest.hooks.iter().any(|h| h == &hook))
                    .map(|p| (p.name.clone(), p.pool.clone()))
                    .collect()
            };
            for (name, pool) in targets {
                let input = call_input.clone();
                let result =
                    with_instance_blocking(pool, move |_inst, cell| cell.call_handle(input)).await;
                if let Err(e) = result {
                    warn!("Plugin '{name}' failed on notify hook '{hook}': {e}");
                }
            }
        });
    }
    /// Run one agent turn on `plugin_id`'s provider by dispatching the
    /// `provider.send` hook. The extism call runs on a dedicated blocking
    /// thread with the provider-send budget (default 300s — deliberately
    /// above the normal 2–180s hook clamp; the plugin's instance timeout was
    /// raised to match at load). Holding the per-plugin mutex for the whole
    /// turn serialises every other dispatch to that plugin — one turn at a
    /// time per plugin (v1).
    ///
    /// While the call is in flight the plugin streams events through the
    /// `peckboard_emit_provider_event` host function; this method only
    /// reports how the CALL ended. `Err` on inactive plugin, trap, timeout,
    /// or an explicit `Verdict::Cancel`.
    pub async fn dispatch_provider_send(
        &self,
        plugin_id: &str,
        payload: serde_json::Value,
    ) -> Result<(), String> {
        let target: Option<Arc<Mutex<PluginCell>>> = {
            let plugins = self.plugins.lock().await;
            plugins
                .iter()
                .find(|p| {
                    p.name == plugin_id
                        && p.is_active()
                        && p.manifest.hooks.iter().any(|h| h == PROVIDER_SEND_HOOK)
                })
                // Always the dedicated provider instance — built whenever
                // the manifest declares provider.send (validated at load).
                .and_then(|p| p.provider_plugin.clone())
        };
        let Some(plugin) = target else {
            return Err(format!(
                "plugin '{plugin_id}' is not active or does not handle {PROVIDER_SEND_HOOK}"
            ));
        };
        let call_input =
            serde_json::json!({ "hook": PROVIDER_SEND_HOOK, "payload": payload }).to_string();
        let call = tokio::task::spawn_blocking(move || {
            // A blocking-pool thread, never an async worker — safe to block
            // on the plugin mutex and safe for the provider host functions
            // to `block_on` the runtime while the wasm call is executing.
            let mut guard = plugin.blocking_lock();
            guard.call_handle(call_input)
        });
        // The extism instance timeout traps the wasm at the provider-send
        // budget; this outer window is only a backstop for that trap
        // failing to fire (e.g. the plugin stuck inside a host call).
        let budget = self.provider_send_timeout + Duration::from_secs(15);
        let joined = tokio::time::timeout(budget, call)
            .await
            .map_err(|_| {
                format!(
                    "{PROVIDER_SEND_HOOK} exceeded its {}s budget",
                    self.provider_send_timeout.as_secs()
                )
            })?
            .map_err(|e| format!("{PROVIDER_SEND_HOOK} task failed: {e}"))?;
        let output = joined.map_err(|e| format!("{PROVIDER_SEND_HOOK} failed: {e}"))?;
        match serde_json::from_str::<Verdict>(&output) {
            Ok(Verdict::Cancel { reason, .. }) => Err(reason),
            _ => Ok(()),
        }
    }

    /// Ask `plugin_id` for a fresh model catalog through the optional
    /// `provider.models` hook. Backs the plugin adapter's
    /// [`crate::provider::agent::AgentProvider::dynamic_models`], so it only
    /// ever runs on the read-only catalog path (`/api/models`, the MCP
    /// `list_models` tool) — never on the dispatch hot path.
    ///
    /// `None` means "serve the catalog captured at registration": the plugin
    /// is inactive, doesn't declare the hook, is busy (below), failed,
    /// answered with anything but a `Verdict::Allow` carrying
    /// `{ models: [...] }`, or handed back a catalog that would not have
    /// passed registration validation.
    ///
    /// The instance is taken with `try_lock`, never awaited: a plugin running
    /// a `provider.send` turn holds its single extism instance for up to the
    /// entire provider-send budget, and listing models must not stall behind
    /// a turn.
    pub async fn dispatch_provider_models(
        &self,
        plugin_id: &str,
    ) -> Option<Vec<crate::provider::stream::ModelInfo>> {
        let target: Arc<Mutex<PluginCell>> = {
            let plugins = self.plugins.lock().await;
            plugins
                .iter()
                .find(|p| {
                    p.name == plugin_id
                        && p.is_active()
                        && p.manifest.hooks.iter().any(|h| h == PROVIDER_MODELS_HOOK)
                })
                .and_then(|p| p.provider_plugin.clone())?
        };
        let provider_id = {
            let owned = self.plugin_providers.lock().await;
            owned
                .iter()
                .find(|(_, plug)| plug.as_str() == plugin_id)
                .map(|(prov, _)| prov.clone())?
        };
        let call_input = serde_json::json!({
            "hook": PROVIDER_MODELS_HOOK,
            "payload": { "provider_id": provider_id },
        })
        .to_string();
        // `try_lock` inside the blocking thread: the wasm call may run for the
        // whole instance budget, which must never happen on an async worker.
        let output = tokio::task::spawn_blocking(move || {
            let mut guard = target.try_lock().ok()?;
            Some(guard.call_handle(call_input))
        })
        .await
        .ok()??;
        let output = match output {
            Ok(o) => o,
            Err(e) => {
                warn!("Plugin '{plugin_id}' failed on {PROVIDER_MODELS_HOOK}: {e}");
                return None;
            }
        };
        let payload = match serde_json::from_str::<Verdict>(&output) {
            Ok(Verdict::Allow {
                payload: Some(payload),
            }) => payload,
            _ => return None,
        };
        let models: Vec<crate::provider::stream::ModelInfo> =
            serde_json::from_value(payload.get("models")?.clone()).ok()?;
        if let Err(e) = crate::provider::plugin_provider::validate_refresh_models(&models) {
            warn!("Plugin '{plugin_id}' returned an invalid {PROVIDER_MODELS_HOOK} catalog: {e}");
            return None;
        }
        Some(models)
    }
    /// Call `hook` on exactly one plugin and return the payload it answered
    /// with. For request/response hooks addressed to a known owner (the
    /// terminal host resolver): `Err` when the plugin is not active, does
    /// not declare the hook, lacks `required_permission`, fails, cancels
    /// (the reason is returned), or answers without a payload.
    pub async fn call_plugin_hook(
        &self,
        plugin_id: &str,
        hook: &str,
        required_permission: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let pool = {
            let plugins = self.plugins.lock().await;
            let Some(p) = plugins.iter().find(|p| p.name == plugin_id) else {
                return Err(format!("plugin '{plugin_id}' is not installed"));
            };
            if !p.is_active() {
                return Err(format!("plugin '{plugin_id}' is not active"));
            }
            if !p.manifest.hooks.iter().any(|h| h == hook) {
                return Err(format!("plugin '{plugin_id}' does not handle {hook}"));
            }
            if !p
                .manifest
                .permissions
                .iter()
                .any(|x| x == required_permission)
            {
                return Err(format!(
                    "plugin '{plugin_id}' lacks the '{required_permission}' permission"
                ));
            }
            p.pool.clone()
        };
        let input = serde_json::json!({ "hook": hook, "payload": payload }).to_string();
        let output = with_instance_blocking(pool, move |_inst, cell| cell.call_handle(input))
            .await
            .map_err(|e| format!("plugin '{plugin_id}' failed on {hook}: {e}"))?;
        match serde_json::from_str::<Verdict>(&output) {
            Ok(Verdict::Allow {
                payload: Some(payload),
            }) => Ok(payload),
            Ok(Verdict::Cancel { reason, .. }) => Err(reason),
            Ok(_) => Err(format!("plugin '{plugin_id}' gave no answer to {hook}")),
            Err(e) => Err(format!("plugin '{plugin_id}' answered {hook} badly: {e}")),
        }
    }

    /// Call `hook` on every active plugin that declares it and holds
    /// `required_permission`, collecting each `(plugin_id, payload)` answer.
    /// Plugins that fail, skip, or cancel are left out (failures logged).
    pub async fn collect_hook(
        &self,
        hook: &str,
        required_permission: &str,
        payload: serde_json::Value,
    ) -> Vec<(String, serde_json::Value)> {
        let targets: Vec<String> = {
            let plugins = self.plugins.lock().await;
            plugins
                .iter()
                .filter(|p| {
                    p.is_active()
                        && p.manifest.hooks.iter().any(|h| h == hook)
                        && p.manifest
                            .permissions
                            .iter()
                            .any(|x| x == required_permission)
                })
                .map(|p| p.name.clone())
                .collect()
        };
        let mut out = Vec::new();
        for name in targets {
            match self
                .call_plugin_hook(&name, hook, required_permission, payload.clone())
                .await
            {
                Ok(answer) => out.push((name, answer)),
                Err(e) => warn!("{e}"),
            }
        }
        out
    }

    /// Whether `plugin_id` is active and was granted `permission`.
    pub async fn plugin_has_permission(&self, plugin_id: &str, permission: &str) -> bool {
        let plugins = self.plugins.lock().await;
        plugins.iter().any(|p| {
            p.name == plugin_id
                && p.is_active()
                && p.manifest.permissions.iter().any(|x| x == permission)
        })
    }

    /// Tell `plugin_id` that the user interrupted the turn running on
    /// `provider_id` for `session_id`, through the optional
    /// `provider.interrupt` hook. Fire-and-forget: this returns immediately
    /// and the dispatch runs in a background task. No-op for a plugin that
    /// doesn't declare the hook (every plugin registered before it existed).
    ///
    /// This is NOT what stops the turn. The caller
    /// (`PluginProviderAdapter::interrupt`) has already set the cooperative
    /// stop flag the plugin polls, and the per-call WASM timeout is the hard
    /// backstop. A plugin gets ONE extism instance, so this dispatch waits on
    /// the same per-plugin mutex the in-flight `provider.send` call holds and
    /// therefore lands once that call has returned; its job is releasing what
    /// the turn owns OUTSIDE the wasm (an upstream request, a remote session),
    /// not preempting it.
    pub fn dispatch_provider_interrupt(
        &self,
        plugin_id: &str,
        session_id: &str,
        provider_id: &str,
    ) {
        let plugins = self.plugins.clone();
        let plugin_id = plugin_id.to_string();
        let call_input = serde_json::json!({
            "hook": PROVIDER_INTERRUPT_HOOK,
            "payload": { "session_id": session_id, "provider_id": provider_id },
        })
        .to_string();
        // Same shape as `dispatch_provider_send`: the wasm trap fires at the
        // instance budget, this window only backstops that failing to fire.
        let budget = self.provider_send_timeout + Duration::from_secs(15);
        tokio::spawn(async move {
            let target: Option<Arc<Mutex<PluginCell>>> = {
                let loaded = plugins.lock().await;
                loaded
                    .iter()
                    .find(|p| {
                        p.name == plugin_id
                            && p.is_active()
                            && p.manifest
                                .hooks
                                .iter()
                                .any(|h| h == PROVIDER_INTERRUPT_HOOK)
                    })
                    .and_then(|p| p.provider_plugin.clone())
            };
            let Some(plugin) = target else {
                return;
            };
            let call = tokio::task::spawn_blocking(move || {
                let mut guard = plugin.blocking_lock();
                guard.call_handle(call_input)
            });
            match tokio::time::timeout(budget, call).await {
                Ok(Ok(Ok(_))) => {}
                Ok(Ok(Err(e))) => {
                    warn!("Plugin '{plugin_id}' failed on {PROVIDER_INTERRUPT_HOOK}: {e}")
                }
                Ok(Err(e)) => {
                    warn!("Plugin '{plugin_id}' {PROVIDER_INTERRUPT_HOOK} task failed: {e}")
                }
                Err(_) => warn!(
                    "Plugin '{plugin_id}' {PROVIDER_INTERRUPT_HOOK} exceeded its {}s budget",
                    budget.as_secs()
                ),
            }
        });
    }

    /// Reconcile plugin-registered AI providers against the current plugin
    /// set. Called after startup `load_all` and after any change to the set
    /// (approve/deny, install, uninstall):
    ///
    /// 1. Unregister providers whose owning plugin is gone or inactive (and
    ///    flag its in-flight turns to stop).
    /// 2. Dispatch `provider.register` to every active declaring plugin that
    ///    doesn't already own a provider; the plugin stages a registration
    ///    via `peckboard_register_provider`, which is validated (id charset,
    ///    collision — a plugin can never displace a provider it doesn't own,
    ///    native ones included) and applied to the bound registry as a
    ///    [`crate::provider::plugin_provider::PluginProviderAdapter`].
    ///
    /// Plugins that already own a provider are not re-dispatched — their
    /// catalog is fixed for the life of the loaded instance (a reinstall
    /// reloads it), and re-dispatching would block behind any in-flight
    /// `provider.send` turn on the per-plugin mutex.
    ///
    /// No-op until [`PluginManager::set_provider_registry`] binds a registry
    /// (which also stores the `Weak` self-reference the adapters dispatch
    /// through).
    pub async fn sync_plugin_providers(&self) {
        let Some(registry) = self
            .provider_registry
            .read()
            .ok()
            .and_then(|g| g.clone())
            .and_then(|w| w.upgrade())
        else {
            return;
        };
        let Some(self_arc) = self
            .self_weak
            .read()
            .ok()
            .and_then(|g| g.clone())
            .and_then(|w| w.upgrade())
        else {
            return;
        };

        // Plugins currently active and declaring the register hook.
        let mut targets: Vec<(String, Arc<Mutex<PluginCell>>, PendingProviderSlot)> = {
            let plugins = self.plugins.lock().await;
            plugins
                .iter()
                .filter(|p| {
                    p.is_active() && p.manifest.hooks.iter().any(|h| h == PROVIDER_REGISTER_HOOK)
                })
                // The dedicated provider instance always exists here: the
                // register hook requires provider.send (validated at load),
                // which builds it.
                .filter_map(|p| {
                    let cell = p.provider_plugin.clone()?;
                    Some((p.name.clone(), cell, p.pending_provider.clone()))
                })
                .collect()
        };
        {
            let mut owned = self.plugin_providers.lock().await;
            // 1. Providers of plugins that are gone or inactive.
            let active: std::collections::HashSet<&str> =
                targets.iter().map(|(n, ..)| n.as_str()).collect();
            let stale: Vec<(String, String)> = owned
                .iter()
                .filter(|(_, plugin)| !active.contains(plugin.as_str()))
                .map(|(prov, plug)| (prov.clone(), plug.clone()))
                .collect();
            for (provider_id, plugin_id) in stale {
                registry.unregister(&provider_id).await;
                self.provider_runtime.request_stop_for_plugin(&plugin_id);
                owned.remove(&provider_id);
            }
            // 2. Only dispatch to plugins that don't already own a provider.
            let registered: std::collections::HashSet<String> = owned.values().cloned().collect();
            targets.retain(|(n, ..)| !registered.contains(n));
        }

        for (name, plugin, slot) in targets {
            if let Ok(mut staged) = slot.write() {
                *staged = None;
            }
            let call_input =
                serde_json::json!({ "hook": PROVIDER_REGISTER_HOOK, "payload": {} }).to_string();
            let result = tokio::task::spawn_blocking(move || {
                let mut guard = plugin.blocking_lock();
                guard.call_handle(call_input)
            })
            .await;
            match result {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    warn!("Plugin '{name}' failed on {PROVIDER_REGISTER_HOOK}: {e}");
                    continue;
                }
                Err(e) => {
                    warn!("Plugin '{name}' {PROVIDER_REGISTER_HOOK} task failed: {e}");
                    continue;
                }
            }
            let Some(reg) = slot.read().ok().and_then(|s| s.clone()) else {
                info!("Plugin '{name}' handled {PROVIDER_REGISTER_HOOK} without registering");
                continue;
            };
            // The host function already shape-validated; re-check so a
            // bypassed slot write can't smuggle a bad id in.
            if let Err(e) = crate::provider::plugin_provider::validate_registration(&reg) {
                warn!("Plugin '{name}' provider registration invalid: {e}");
                continue;
            }
            let mut owned = self.plugin_providers.lock().await;
            // A plugin may never displace a provider it doesn't own —
            // native providers and other plugins' providers included.
            if !owned.contains_key(&reg.id) && registry.get_info(&reg.id).await.is_some() {
                warn!(
                    "Plugin '{name}' tried to register provider '{}', which already exists — skipped",
                    reg.id
                );
                continue;
            }
            if owned.get(&reg.id).is_some_and(|p| p != &name) {
                warn!(
                    "Plugin '{name}' tried to register provider '{}', owned by another plugin — skipped",
                    reg.id
                );
                continue;
            }
            let adapter = Arc::new(
                crate::provider::plugin_provider::PluginProviderAdapter::new(
                    &reg,
                    name.clone(),
                    self_arc.clone(),
                    self.provider_runtime.clone(),
                ),
            );
            let info = crate::provider::registry::ProviderInfo {
                id: reg.id.clone(),
                display_name: reg.display_name.clone(),
                models: reg.models.clone(),
                effort_levels: reg.effort_levels.clone(),
                capabilities: crate::provider::plugin_provider::effective_capabilities(&reg),
            };
            registry.register(adapter, info).await;
            owned.insert(reg.id.clone(), name.clone());
            info!("Plugin '{name}' registered provider '{}'", reg.id);
        }
    }
    /// Dispatch a public HTTP request to whichever loaded plugin owns
    /// the route, returning the plugin's complete HTTP response.
    ///
    /// This backs the public `/plugin-api/*` surface (see
    /// `src/routes/plugin_api.rs`). It is deliberately generic: core
    /// knows nothing about API keys, scopes, or any specific endpoint.
    /// A plugin claims a route by declaring it in its manifest's
    /// `http_routes` (e.g. `"GET /plugin-api/cards/:id"`) AND listing
    /// [`HTTP_REQUEST_HOOK`] in its `hooks`; it then receives the
    /// request as the hook payload (a [`super::hooks::PluginHttpRequest`])
    /// and returns the response as the payload of a [`Verdict::Allow`]
    /// (a [`PluginHttpResponse`]).
    ///
    /// Matching plugins are consulted in load order:
    /// - `Verdict::Allow { payload }` → that response is returned.
    /// - `Verdict::Cancel { reason }` → a 500 error response carrying
    ///   the reason is returned. (A plugin that wants a specific status
    ///   such as 401/404 returns it via `Allow`, not `Cancel`.)
    /// - `Verdict::Skip`, an invalid verdict, or a plugin call failure →
    ///   the next matching plugin is tried.
    ///
    /// If no plugin declares a matching route, [`PluginHttpOutcome::NoRoute`]
    /// is returned (the route layer maps that to 404). If a plugin *did*
    /// claim the route but every matching plugin declined or errored, a
    /// 500 is returned rather than 404 — the route exists, it just
    /// failed to produce a response.
    pub async fn serve_http(
        &self,
        method: &str,
        path: &str,
        query: &str,
        headers: &BTreeMap<String, String>,
        body: &str,
    ) -> PluginHttpOutcome {
        // Find which plugins claim a route matching this request, with
        // the path params each pattern captured. Hold the outer lock
        // only long enough to clone the per-plugin pool handle.
        // (plugin name, instance pool, captured path params) for each
        // plugin whose declared routes match this request.
        type HttpTarget = (String, Arc<PluginPool>, BTreeMap<String, String>);
        let targets: Vec<HttpTarget> = {
            let plugins = self.plugins.lock().await;
            plugins
                .iter()
                .filter(|p| {
                    p.is_active() && p.manifest.hooks.iter().any(|h| h == HTTP_REQUEST_HOOK)
                })
                .filter_map(|p| {
                    p.manifest
                        .http_routes
                        .iter()
                        .find_map(|route| match_http_route(route, method, path))
                        .map(|params| (p.name.clone(), p.pool.clone(), params))
                })
                .collect()
        };

        if targets.is_empty() {
            return PluginHttpOutcome::NoRoute;
        }

        let payload = serde_json::json!({
            "method": method,
            "path": path,
            "query": query,
            "headers": headers,
            "body": body,
        });

        for (name, pool, params) in targets {
            let mut req_payload = payload.clone();
            req_payload["params"] = serde_json::json!(params);
            let call_input = serde_json::json!({
                "hook": HTTP_REQUEST_HOOK,
                "payload": req_payload,
            });

            let input = call_input.to_string();
            let result =
                with_instance_blocking(pool, move |_inst, cell| cell.call_handle(input)).await;

            match result {
                Ok(output) => match serde_json::from_str::<Verdict>(&output) {
                    Ok(verdict) => match verdict {
                        Verdict::Allow { payload } => {
                            return verdict_to_outcome(payload.unwrap_or_default(), &name);
                        }
                        Verdict::Cancel { reason, .. } => {
                            info!(
                                "Plugin '{name}' cancelled http route '{method} {path}': {reason}"
                            );
                            return error_outcome(500, &reason);
                        }
                        Verdict::Skip => {
                            // No opinion — let the next matching plugin try.
                        }
                        Verdict::Defer { .. } => {
                            warn!(
                                "Plugin '{name}' returned an unexpected defer verdict for http route '{method} {path}'; treating as skip"
                            );
                        }
                    },
                    Err(e) => {
                        warn!("Plugin '{name}' returned invalid http verdict for '{path}': {e}");
                    }
                },
                Err(e) => {
                    warn!("Plugin '{name}' failed serving http route '{path}': {e}");
                }
            }
        }

        // A plugin claimed the route but none produced a usable response.
        error_outcome(500, "plugin did not produce a response")
    }

    /// Dispatch an **authenticated** HTTP request (the `require_auth`-guarded
    /// `/api/plugin-ui/*` surface, see `src/routes/plugin_ui.rs`) to whichever
    /// plugin owns the route via its manifest `ui_routes` + the
    /// [`HTTP_AUTHED_HOOK`]. Unlike [`serve_http`], the request runs on behalf
    /// of the verified `user_id`: core sets a trusted user-authority context in
    /// the plugin's host state for exactly the span of the `handle` call (so the
    /// plugin's scoped host functions may act under the user), and the user is
    /// echoed in the payload. The context is cleared the instant `handle`
    /// returns — it must never outlive its request.
    pub async fn serve_http_authed(
        &self,
        user_id: &str,
        method: &str,
        path: &str,
        query: &str,
        headers: &BTreeMap<String, String>,
        body: &str,
    ) -> PluginHttpOutcome {
        type AuthedTarget = (String, Arc<PluginPool>, BTreeMap<String, String>);
        let targets: Vec<AuthedTarget> = {
            let plugins = self.plugins.lock().await;
            plugins
                .iter()
                .filter(|p| p.is_active() && p.manifest.hooks.iter().any(|h| h == HTTP_AUTHED_HOOK))
                .filter_map(|p| {
                    p.manifest
                        .ui_routes
                        .iter()
                        .find_map(|route| match_http_route(route, method, path))
                        .map(|params| (p.name.clone(), p.pool.clone(), params))
                })
                .collect()
        };

        if targets.is_empty() {
            return PluginHttpOutcome::NoRoute;
        }

        let payload = serde_json::json!({
            "method": method,
            "path": path,
            "query": query,
            "headers": headers,
            "body": body,
            "user": { "id": user_id },
        });

        // Resolve an optional folder scope from the request: a project- or
        // session-scoped page (see `project_items` / `session_items`) sends its
        // id as a header, which the frontend injects from the page context. We
        // look up the folder it belongs to so the plugin's folder-scoped host
        // functions run there. The id is only a *scope selector* — the authed
        // surface already runs under the user's full authority, so this grants
        // no access the user doesn't already have; an unknown id just yields no
        // scope (the host functions then refuse with "caller has no folder
        // scope") rather than an error here.
        let scope = self.resolve_authed_scope(headers).await;

        for (name, pool, params) in targets {
            let mut req_payload = payload.clone();
            req_payload["params"] = serde_json::json!(params);
            let call_input = serde_json::json!({
                "hook": HTTP_AUTHED_HOOK,
                "payload": req_payload,
            });

            let input = call_input.to_string();
            // Land the trusted user context on the checked-out instance's own
            // slot only while the call holds it, then clear it before the
            // instance returns to the pool — so a concurrent authed request
            // can't observe it.
            let ctx = super::host::UserContext {
                user_id: user_id.to_string(),
                folder_id: scope.folder_id.clone(),
                project_id: scope.project_id.clone(),
                session_id: scope.session_id.clone(),
            };
            let result = with_instance_blocking(pool, move |inst, cell| {
                if let Ok(mut s) = inst.user.write() {
                    *s = Some(ctx);
                }
                let out = cell.call_handle(input);
                if let Ok(mut s) = inst.user.write() {
                    *s = None;
                }
                out
            })
            .await;

            match result {
                Ok(output) => match serde_json::from_str::<Verdict>(&output) {
                    Ok(Verdict::Allow { payload }) => {
                        return verdict_to_outcome(payload.unwrap_or_default(), &name);
                    }
                    Ok(Verdict::Cancel { reason, .. }) => {
                        info!("Plugin '{name}' cancelled authed route '{method} {path}': {reason}");
                        return error_outcome(500, &reason);
                    }
                    Ok(Verdict::Skip) => {}
                    Ok(Verdict::Defer { .. }) => {
                        warn!(
                            "Plugin '{name}' returned an unexpected defer verdict for authed route '{path}'; treating as skip"
                        );
                    }
                    Err(e) => {
                        warn!("Plugin '{name}' returned invalid authed verdict for '{path}': {e}");
                    }
                },
                Err(e) => {
                    warn!("Plugin '{name}' failed serving authed route '{path}': {e}");
                }
            }
        }

        error_outcome(500, "plugin did not produce a response")
    }

    /// Resolve the folder scope for an authed plugin request from its headers.
    /// Most specific wins: `x-peckboard-session-id`, then
    /// `x-peckboard-project-id`, then `x-peckboard-folder-id` (a Folders-page
    /// item, which names its folder directly and so carries no project or
    /// session). The folder — and the project, for a session — is taken from
    /// the looked-up row, never from the header itself, so a caller cannot
    /// claim a folder that doesn't exist. A missing or unknown id yields an
    /// empty scope — the host functions then refuse a folder-scoped call,
    /// which is the correct "no scope" behaviour.
    async fn resolve_authed_scope(&self, headers: &BTreeMap<String, String>) -> AuthedScope {
        let Some(db) = self.db.as_ref() else {
            return AuthedScope::default();
        };
        // Header names arrive lowercased (axum `HeaderName`).
        if let Some(sid) = headers
            .get("x-peckboard-session-id")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            && let Ok(Some(session)) = db.get_session(sid).await
        {
            return AuthedScope {
                folder_id: Some(session.folder_id),
                project_id: session.project_id,
                session_id: Some(session.id),
            };
        }
        if let Some(pid) = headers
            .get("x-peckboard-project-id")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            && let Ok(Some(project)) = db.get_project(pid).await
        {
            return AuthedScope {
                folder_id: Some(project.folder_id),
                project_id: Some(project.id),
                session_id: None,
            };
        }
        if let Some(fid) = headers
            .get("x-peckboard-folder-id")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            && let Ok(Some(folder)) = db.get_folder(fid).await
        {
            return AuthedScope {
                folder_id: Some(folder.id),
                project_id: None,
                session_id: None,
            };
        }
        AuthedScope::default()
    }

    /// Check if any *active* (approved) plugins are registered for a given
    /// hook. A pending/denied plugin is inert, so it must not count as a
    /// listener — otherwise callers would dispatch a hook to nobody.
    pub async fn has_listeners(&self, hook: &str) -> bool {
        let plugins = self.plugins.lock().await;
        plugins
            .iter()
            .any(|p| p.is_active() && p.manifest.hooks.contains(&hook.to_string()))
    }

    /// The approval state of every loaded WASM plugin, for the
    /// `/api/plugins` catalog and the approval prompt.
    pub async fn wasm_plugins(&self) -> Vec<WasmPluginInfo> {
        let plugins = self.plugins.lock().await;
        plugins.iter().map(|p| p.to_info()).collect()
    }

    /// The manifest-declared settings schema of a loaded WASM plugin, or
    /// `None` when no plugin with that id is loaded. Exposed regardless of
    /// approval status — editing settings is safe while a plugin is inert
    /// (plugin code that reads them doesn't run until approval), and
    /// configuring before approving is a natural order.
    pub async fn settings_schema_for(&self, plugin_id: &str) -> Option<SettingsSchema> {
        let plugins = self.plugins.lock().await;
        plugins
            .iter()
            .find(|p| p.name == plugin_id)
            .map(|p| SettingsSchema::new(p.manifest.settings.clone()))
    }

    /// Record an operator's approve/deny decision for a plugin's declared
    /// hook set, persist it (so it survives restarts), and flip the loaded
    /// plugin's state. Approving runs the deferred `init`. Returns the
    /// updated info, or `None` if no plugin with that id is loaded.
    ///
    /// The decision is stored against the plugin's *current* canonical hook
    /// set, so it only re-applies on the next load while the plugin keeps
    /// asking for the same hooks.
    pub async fn decide(
        &self,
        plugin_id: &str,
        approve: bool,
    ) -> anyhow::Result<Option<WasmPluginInfo>> {
        // Snapshot what we need without holding the outer lock across the
        // (up to 2s) `init` call.
        let target = {
            let plugins = self.plugins.lock().await;
            plugins.iter().find(|p| p.name == plugin_id).map(|p| {
                (
                    p.pool.clone(),
                    p.provider_plugin.clone(),
                    p.hooks_canonical.clone(),
                )
            })
        };
        let Some((pool, provider_plugin, hooks_canonical)) = target else {
            return Ok(None);
        };

        let status = if approve {
            APPROVAL_APPROVED
        } else {
            APPROVAL_DENIED
        };
        if let Some(db) = &self.db {
            db.set_plugin_approval(plugin_id, &hooks_canonical, status)
                .await?;
        }

        // Approving runs the deferred `init` — on every pooled instance (the
        // plugin was inert until now, so they are all idle; in practice just
        // the first) and on the provider instance too, when the plugin has
        // one. Denying leaves the plugin inert with `init` never run.
        let mut init_error = None;
        let new_state = if approve {
            let init_config = read_plugin_config(&self.plugins_dir, plugin_id);
            for inst in pool.idle_snapshot() {
                let mut guard = inst.cell.lock().await;
                if let Err(e) = run_init(&mut guard.plugin, init_config.clone()) {
                    warn!("Plugin '{plugin_id}' init failed on approval: {e}");
                    init_error = init_error.or(Some(e));
                }
            }
            if let Some(pp) = provider_plugin {
                let mut guard = pp.lock().await;
                if let Err(e) = run_init(&mut guard.plugin, init_config) {
                    warn!("Plugin '{plugin_id}' provider-instance init failed on approval: {e}");
                    init_error = init_error.or(Some(e));
                }
            }
            ApprovalState::Approved
        } else {
            ApprovalState::Denied
        };

        // Apply the new state to the loaded entry, then report it back
        // (manifest metadata and all) from the single `to_info` source.
        let mut plugins = self.plugins.lock().await;
        let Some(p) = plugins.iter_mut().find(|p| p.name == plugin_id) else {
            return Ok(None);
        };
        p.approval = new_state;
        p.init_error = init_error;
        Ok(Some(p.to_info()))
    }

    /// Install an already-integrity-checked plugin `.wasm` (verified by the
    /// caller against the registry's SHA-256): load it into the running
    /// manager and, on success, persist it as `<plugins_dir>/<id>.wasm` so
    /// it returns on the next start. The plugin loads **inert** — it goes
    /// through the same approval gate as any other, so installing it grants
    /// it nothing until the operator approves its hooks.
    ///
    /// The bytes are loaded BEFORE the file is written, so a broken or
    /// malicious upgrade can't clobber a working install: if it doesn't
    /// load, nothing on disk changes. A successful install of a plugin id
    /// that's already loaded replaces (upgrades) it, shutting the old
    /// instance down first.
    pub async fn install(&self, id: &str, wasm: &[u8]) -> anyhow::Result<WasmPluginInfo> {
        if !is_safe_plugin_id(id) {
            anyhow::bail!("invalid plugin id '{id}' (expected ^[a-z0-9_-]+$)");
        }
        if self.db.is_none() {
            anyhow::bail!("this plugin manager cannot install plugins");
        }

        // Load from memory first — this validates the module, runs its
        // manifest, and enforces the hook allowlist before anything touches
        // disk.
        let loaded = self.load_plugin_from(id.to_string(), Wasm::data(wasm.to_vec()))?;
        let info = loaded.to_info();

        // Persist it (temp + rename, so a crash mid-write can't leave a
        // truncated .wasm that fails to load next start).
        std::fs::create_dir_all(&self.plugins_dir)?;
        let dest = self.plugins_dir.join(format!("{id}.wasm"));
        let tmp = self.plugins_dir.join(format!(".{id}.wasm.tmp"));
        std::fs::write(&tmp, wasm)?;
        std::fs::rename(&tmp, &dest)?;

        // Swap it into the live set, replacing (upgrading) any same-id
        // plugin already loaded.
        {
            let mut plugins = self.plugins.lock().await;
            if let Some(pos) = plugins.iter().position(|p| p.name == loaded.name) {
                let old = plugins.remove(pos);
                for inst in old.pool.idle_snapshot() {
                    let mut guard = inst.cell.lock().await;
                    if let Err(e) = guard.plugin.call::<&str, String>("shutdown", "") {
                        warn!("Plugin '{}' shutdown on upgrade failed: {e}", loaded.name);
                    }
                }
            }
            plugins.push(loaded);
        }
        info!("Installed plugin '{id}' ({} hooks)", info.hooks.len());
        Ok(info)
    }

    /// Resolve `id` against the configured plugin registries (the
    /// `PECKBOARD_PLUGIN_REGISTRY_URL` env override first, then the
    /// operator's repository rows), download + integrity-check the listed
    /// `.wasm`, and install/upgrade it via [`Self::install`]. `repository`
    /// restricts the search to a single registry url.
    ///
    /// This is the resolver behind the `upgrade_plugin` MCP tool. The HTTP
    /// `registry/install` route keeps its own inline copy so it can map each
    /// failure mode to a distinct status code (404 / 409 / 502); here every
    /// failure is a plain `anyhow` error surfaced to the calling agent.
    pub async fn install_from_registry(
        &self,
        id: &str,
        repository: Option<&str>,
    ) -> anyhow::Result<WasmPluginInfo> {
        use super::registry;

        // First-party ids are compiled in (or embedded WASM) and owned by
        // the binary: a registry entry under the same id must never replace
        // them. The HTTP route only ever activates the bundled code for
        // these ids; this path has no such activation, so it refuses.
        if super::crates::is_crate_plugin_id(id) || FIRST_PARTY_PLUGIN_IDS.contains(&id) {
            anyhow::bail!(
                "'{id}' is a bundled first-party plugin and cannot be upgraded from a registry"
            );
        }
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("this plugin manager cannot install plugins"))?;

        // Candidate registries: env override first, then DB rows (de-duped).
        let mut repos: Vec<String> = Vec::new();
        if let Some((_, url)) = registry::env_repository() {
            repos.push(url);
        }
        for row in db.list_plugin_repositories().await? {
            if !repos.iter().any(|u| u == &row.url) {
                repos.push(row.url);
            }
        }
        if let Some(want) = repository {
            repos.retain(|u| u == want);
        }
        if repos.is_empty() {
            anyhow::bail!("no plugin registry configured");
        }

        let client = crate::http_client::client();
        let mut found: Option<registry::RegistryEntry> = None;
        for url in &repos {
            if let Ok(index) = registry::fetch_index(&client, url).await
                && let Some(entry) = index.plugins.into_iter().find(|e| e.id == id)
            {
                found = Some(entry);
                break;
            }
        }
        let Some(entry) = found else {
            anyhow::bail!("no plugin '{id}' in the registry");
        };

        let running = registry::peckboard_version();
        if !registry::is_compatible(running, entry.min_peckboard.as_deref()) {
            anyhow::bail!(
                "plugin '{id}' requires Peckboard >= {} (running {running})",
                entry.min_peckboard.as_deref().unwrap_or("?")
            );
        }

        let bytes = registry::download_and_verify(&client, &entry.url, &entry.sha256)
            .await
            .map_err(|e| anyhow::anyhow!("download failed: {e}"))?;
        self.install(&entry.id, &bytes).await
    }

    /// Uninstall a loaded WASM plugin: shut its instance down, drop it from
    /// the live set, and delete its `<id>.wasm` from disk so it does not
    /// reload on the next start. Also clears the operator's stored approval
    /// decision and the plugin's persisted settings, so reinstalling the same
    /// id later starts clean — inert and `pending`, with schema-default
    /// settings — rather than silently inheriting an old grant or stale config.
    ///
    /// Returns `true` when a plugin with that id was loaded and removed,
    /// `false` when none matched (the route maps that to 404). Built-in
    /// plugins live in a separate, statically-linked registry and are never
    /// in this set, so they can't be reached through here.
    ///
    /// The id is validated as a safe bare plugin id before any filesystem
    /// access, so a crafted id can't delete a file outside the plugins dir.
    pub async fn uninstall(&self, id: &str) -> anyhow::Result<bool> {
        if !is_safe_plugin_id(id) {
            anyhow::bail!("invalid plugin id '{id}' (expected ^[a-z0-9_-]+$)");
        }

        // Drop it from the live set (shutting the instance down) before
        // touching disk. If no plugin with that id is loaded, there is
        // nothing to uninstall.
        let removed = {
            let mut plugins = self.plugins.lock().await;
            match plugins.iter().position(|p| p.name == id) {
                Some(pos) => {
                    let old = plugins.remove(pos);
                    for inst in old.pool.idle_snapshot() {
                        let mut guard = inst.cell.lock().await;
                        if let Err(e) = guard.plugin.call::<&str, String>("shutdown", "") {
                            warn!("Plugin '{id}' shutdown on uninstall failed: {e}");
                        }
                    }
                    true
                }
                None => false,
            }
        };
        if !removed {
            return Ok(false);
        }

        // Delete the persisted `.wasm` so it doesn't reload next start. A
        // missing file is fine (already gone); any other error is real.
        let dest = self.plugins_dir.join(format!("{id}.wasm"));
        match std::fs::remove_file(&dest) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }

        // Clear persisted approval + settings so a reinstall starts clean.
        if let Some(db) = &self.db {
            db.delete_plugin_approval(id).await?;
            db.delete_plugin_settings(id).await?;
        }

        info!("Uninstalled plugin '{id}'");
        Ok(true)
    }

    /// Shut down all loaded plugins.
    pub async fn shutdown(&self) {
        let mut plugins = self.plugins.lock().await;
        for loaded in plugins.iter() {
            for inst in loaded.pool.idle_snapshot() {
                let mut guard = inst.cell.lock().await;
                if let Err(e) = guard.plugin.call::<&str, String>("shutdown", "") {
                    warn!("Plugin '{}' shutdown failed: {e}", loaded.name);
                }
            }
        }
        plugins.clear();
        info!("All plugins shut down");
    }

    /// Get the list of loaded plugin names.
    pub async fn loaded_plugins(&self) -> Vec<String> {
        let plugins = self.plugins.lock().await;
        plugins.iter().map(|p| p.name.clone()).collect()
    }

    /// Get registered hooks across all plugins.
    pub async fn registered_hooks(&self) -> HashMap<String, Vec<String>> {
        let plugins = self.plugins.lock().await;
        let mut map: HashMap<String, Vec<String>> = HashMap::new();
        for loaded in plugins.iter() {
            if !loaded.is_active() {
                continue;
            }
            for hook in &loaded.manifest.hooks {
                map.entry(hook.clone())
                    .or_default()
                    .push(loaded.name.clone());
            }
        }
        map
    }

    /// Collect the UI panels every loaded plugin declares, tagged with the
    /// declaring plugin's name, for the `/api/plugins` catalog.
    ///
    /// This is the security choke point for plugin-contributed UI: the
    /// host renders each returned panel in a sandboxed iframe, so a panel
    /// whose `path` escapes the plugin-owned `/plugin-api/` prefix (an
    /// external URL, a protocol-relative `//host`, an authenticated
    /// `/api/*` route, or a `..` traversal) is dropped here with a warning
    /// rather than handed to the browser. Panels missing an `id`/`title`
    /// are likewise dropped — the UI keys and labels render from them.
    pub async fn ui_panels(&self) -> Vec<UiPanelEntry> {
        let plugins = self.plugins.lock().await;
        let mut out = Vec::new();
        for loaded in plugins.iter() {
            // An unapproved plugin is inert: its panels must not surface
            // in the catalog (and its page wouldn't serve anyway, since
            // `serve_http` skips it too).
            if !loaded.is_active() {
                continue;
            }
            for panel in &loaded.manifest.ui_panels {
                if panel.id.trim().is_empty() || panel.title.trim().is_empty() {
                    warn!(
                        "Plugin '{}' declares a ui_panel with an empty id/title; skipping",
                        loaded.name
                    );
                    continue;
                }
                if !is_valid_panel_path(&panel.path) {
                    warn!(
                        "Plugin '{}' ui_panel '{}' has invalid path '{}' (must be an absolute \
                         /plugin-api/ path); skipping",
                        loaded.name, panel.id, panel.path
                    );
                    continue;
                }
                out.push(UiPanelEntry {
                    plugin: loaded.name.clone(),
                    id: panel.id.clone(),
                    title: panel.title.clone(),
                    path: panel.path.clone(),
                });
            }
        }
        out
    }

    /// Every left-rail entry declared by an active plugin, for the
    /// `/api/plugins` catalog. Inert plugins contribute nothing. An entry
    /// with an empty id/label or a path that escapes the plugin-owned
    /// `/plugin-api/` prefix is dropped with a warning — same safety rule as
    /// [`Self::ui_panels`], so a plugin can't aim the rail button off-origin.
    pub async fn sidebar_items(&self) -> Vec<SidebarItemEntry> {
        let plugins = self.plugins.lock().await;
        collect_items(&plugins, "sidebar_item", |m| &m.sidebar_items)
    }

    /// Full-page entries active plugins contribute to the **project** page
    /// (manifest `project_items`), for the `/api/plugins` catalog. Same
    /// validation as [`Self::sidebar_items`].
    pub async fn project_items(&self) -> Vec<SidebarItemEntry> {
        let plugins = self.plugins.lock().await;
        collect_items(&plugins, "project_item", |m| &m.project_items)
    }

    /// Full-page entries active plugins contribute to the **session** page
    /// (manifest `session_items`), for the `/api/plugins` catalog.
    pub async fn session_items(&self) -> Vec<SidebarItemEntry> {
        let plugins = self.plugins.lock().await;
        collect_items(&plugins, "session_item", |m| &m.session_items)
    }

    /// Full-page entries active plugins contribute to a **Folders** page row
    /// (manifest `folder_items`), for the `/api/plugins` catalog.
    pub async fn folder_items(&self) -> Vec<SidebarItemEntry> {
        let plugins = self.plugins.lock().await;
        collect_items(&plugins, "folder_item", |m| &m.folder_items)
    }

    /// Every MCP tool declared by an active plugin, for merging into the
    /// worker `tools/list`. Inert plugins contribute nothing (their tools
    /// wouldn't dispatch anyway). De-duplicated across plugins by name —
    /// the first active plugin to claim a name wins; a later collision is
    /// dropped with a warning so two plugins can't both shadow one tool
    /// name. (Collisions with *core* tool names are resolved by the caller,
    /// which knows the core set — see `src/routes/mcp.rs`.)
    pub async fn mcp_tools(&self) -> Vec<PluginMcpToolEntry> {
        let plugins = self.plugins.lock().await;
        let mut out: Vec<PluginMcpToolEntry> = Vec::new();
        for loaded in plugins.iter() {
            if !loaded.is_active() {
                continue;
            }
            for tool in &loaded.manifest.mcp_tools {
                if out.iter().any(|t| t.name == tool.name) {
                    warn!(
                        "Plugin '{}' mcp_tool '{}' collides with an already-registered \
                         plugin tool; dropping",
                        loaded.name, tool.name
                    );
                    continue;
                }
                out.push(PluginMcpToolEntry {
                    plugin: loaded.name.clone(),
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    input_schema: tool.input_schema.clone(),
                    worker_allowed: resolve_worker_allowed(
                        &loaded.manifest.permissions,
                        tool.worker_allowed,
                    ),
                });
            }
        }
        out
    }

    /// Dispatch an MCP tool call to the active plugin that declared the tool,
    /// returning the tool result. Mirrors [`Self::serve_http`]: the matched
    /// plugin OWNS the call via the terminal [`MCP_TOOL_INVOKE_HOOK`] hook,
    /// receiving `{tool, arguments, context}` and returning the result as the
    /// payload of a [`Verdict::Allow`].
    ///
    /// Returns:
    /// - `None` if no active plugin declares `tool_name` — the caller falls
    ///   back to core's own tool dispatch.
    /// - `Some(Ok(result))` on a plugin `Allow` (its payload, or `null`).
    /// - `Some(Err(_))` on a plugin `Cancel`, an invalid verdict, or a call
    ///   failure — the caller maps it to a tool error.
    ///
    /// `context` carries the *serializable* slice of the caller's
    /// `ToolCallContext` (session/project/card/folder ids); heavy handles
    /// stay in core and a plugin acts back through host functions.
    pub async fn invoke_mcp_tool(
        &self,
        tool_name: &str,
        arguments: serde_json::Value,
        context: serde_json::Value,
    ) -> Option<anyhow::Result<serde_json::Value>> {
        // Find the single active plugin that declared this tool. Hold the
        // outer lock only long enough to clone its pool handle.
        // (name, instance pool, has `ssh`, has `ssh_keys`)
        type PluginTarget = (String, Arc<PluginPool>, bool, bool);
        let target: Option<PluginTarget> = {
            let plugins = self.plugins.lock().await;
            plugins
                .iter()
                .find(|p| p.is_active() && p.manifest.mcp_tools.iter().any(|t| t.name == tool_name))
                .map(|p| {
                    (
                        p.name.clone(),
                        p.pool.clone(),
                        p.manifest
                            .permissions
                            .iter()
                            .any(|perm| perm.as_str() == "ssh"),
                        p.manifest
                            .permissions
                            .iter()
                            .any(|perm| perm.as_str() == "ssh_keys"),
                    )
                })
        };
        let (name, pool, has_ssh, has_ssh_keys) = target?;

        // The *trusted* caller context, parsed once. It comes from `context` —
        // built by `routes/mcp.rs` from the verified `ToolCallContext` — so the
        // plugin cannot forge the session/folder it is treated as calling from.
        // It is re-landed *inside* the lock on every guest call below (phase 1
        // and each finalize), never before acquiring it, so a concurrent call to
        // the same instance can't clobber it mid-dispatch. `None` (malformed,
        // never expected) leaves scoped host functions to safely refuse.
        let caller_ctx =
            serde_json::from_value::<super::host::InvocationContext>(context.clone()).ok();

        // The evolving `handle` payload. Phase 1 carries just the tool call;
        // each `Defer` round-trip re-enters with `{resume, op_result}` appended
        // so the plugin can finalize (log activity, format the result).
        let mut payload = serde_json::json!({
            "tool": tool_name,
            "arguments": arguments.clone(),
            "context": context.clone(),
        });

        // Bound the defer round-trips: a finalize that itself defers again is
        // legitimate (e.g. `ssh_edit_file`: read then write), but a buggy or
        // hostile plugin must not be able to loop forever.
        const MAX_DEFER_ROUNDTRIPS: usize = 8;
        for _ in 0..=MAX_DEFER_ROUNDTRIPS {
            let call_input = serde_json::json!({
                "hook": MCP_TOOL_INVOKE_HOOK,
                "payload": &payload,
            });

            // The instance is checked out only across the guest call — on a
            // blocking thread (see `with_instance_blocking`). The trusted
            // context is landed and cleared on the checked-out instance's own
            // slot, inside the checkout, so its lifetime matches exactly this
            // call (see `caller_ctx`).
            let output = {
                let input = call_input.to_string();
                let pool = pool.clone();
                let ctx = caller_ctx.clone();
                with_instance_blocking(pool, move |inst, cell| {
                    if let Some(ctx) = ctx
                        && let Ok(mut slot) = inst.invocation.write()
                    {
                        *slot = Some(ctx);
                    }
                    let out = cell.call_handle(input);
                    if let Ok(mut slot) = inst.invocation.write() {
                        *slot = None;
                    }
                    out
                })
                .await
            };

            let output = match output {
                Ok(o) => o,
                Err(e) => {
                    return Some(Err(anyhow::anyhow!(
                        "plugin '{name}' failed to handle tool '{tool_name}': {e}"
                    )));
                }
            };
            let verdict = match serde_json::from_str::<Verdict>(&output) {
                Ok(v) => v,
                Err(e) => {
                    return Some(Err(anyhow::anyhow!(
                        "plugin '{name}' returned an invalid verdict for tool '{tool_name}': {e}"
                    )));
                }
            };

            match verdict {
                Verdict::Allow { payload: out } => {
                    return Some(Ok(out.unwrap_or(serde_json::Value::Null)));
                }
                Verdict::Cancel { reason, .. } => {
                    return Some(Err(anyhow::anyhow!(
                        "plugin '{name}' cancelled tool call: {reason}"
                    )));
                }
                Verdict::Skip => {
                    return Some(Err(anyhow::anyhow!(
                        "plugin '{name}' skipped tool '{tool_name}'"
                    )));
                }
                Verdict::Defer { op, resume } => {
                    // Deferring a host op requires the same capability the
                    // synchronous SSH host functions are gated on; `run_op`
                    // only performs SSH, so require the `ssh` permission.
                    if !has_ssh {
                        return Some(Err(anyhow::anyhow!(
                            "plugin '{name}' deferred a host op for tool '{tool_name}' \
                             but lacks the 'ssh' permission"
                        )));
                    }
                    // Run the slow op with the instance FREE — the lock was
                    // released above, so the dashboard and other tool calls
                    // proceed meanwhile. `op` carries connection secrets and is
                    // never logged.
                    let op_result = match &self.db {
                        Some(db) => {
                            super::ssh::run_op(&op, db, &self.data_dir(), has_ssh_keys).await
                        }
                        None => {
                            serde_json::json!({ "error": "no database bound to this plugin manager" })
                        }
                    };
                    payload = serde_json::json!({
                        "tool": tool_name,
                        "arguments": arguments.clone(),
                        "context": context.clone(),
                        "resume": resume,
                        "op_result": op_result,
                    });
                }
            }
        }

        Some(Err(anyhow::anyhow!(
            "plugin '{name}' exceeded the defer round-trip limit ({MAX_DEFER_ROUNDTRIPS}) \
             for tool '{tool_name}'"
        )))
    }
}

/// The folder scope resolved for an authed plugin request from its
/// project/session header. Empty when the request carried no (known) id.
#[derive(Default)]
struct AuthedScope {
    folder_id: Option<String>,
    project_id: Option<String>,
    session_id: Option<String>,
}

/// Cap on a sidebar/project/session item's inline-SVG `icon`, in bytes.
/// Mirrored client-side in `web/src/utils/pluginIcon.ts`; a real rail icon
/// is a few hundred bytes, so 8 KiB is already generous.
const MAX_SIDEBAR_ICON_LEN: usize = 8192;
/// Collect validated contribution entries (sidebar / project / session items)
/// from the active plugins, applying the same id/label/path checks `ui_panels`
/// and the original `sidebar_items` used. `kind` only labels skip warnings;
/// `select` picks which manifest vector to read.
fn collect_items(
    plugins: &[LoadedPlugin],
    kind: &str,
    select: impl Fn(&PluginManifest) -> &Vec<SidebarItem>,
) -> Vec<SidebarItemEntry> {
    let mut out = Vec::new();
    for loaded in plugins.iter() {
        if !loaded.is_active() {
            continue;
        }
        for item in select(&loaded.manifest) {
            if item.id.trim().is_empty() || item.label.trim().is_empty() {
                warn!(
                    "Plugin '{}' declares a {kind} with an empty id/label; skipping",
                    loaded.name
                );
                continue;
            }
            if !is_valid_panel_path(&item.path) {
                warn!(
                    "Plugin '{}' {kind} '{}' has invalid path '{}' (must be an \
                     absolute /plugin-api/ path); skipping",
                    loaded.name, item.id, item.path
                );
                continue;
            }
            // Icons pass through size/shape-gated only — the web client does
            // the real allowlist sanitization before rendering. This guard
            // just keeps a hostile manifest from bloating /api/plugins or
            // smuggling non-SVG payloads into the catalog.
            let icon = accept_item_icon(item.icon.as_deref());
            if item.icon.is_some() && icon.is_none() {
                warn!(
                    "Plugin '{}' {kind} '{}' icon rejected (must be inline \
                     <svg…> markup, <= {} bytes); using the default icon",
                    loaded.name, item.id, MAX_SIDEBAR_ICON_LEN
                );
            }
            out.push(SidebarItemEntry {
                plugin: loaded.name.clone(),
                id: item.id.clone(),
                label: item.label.clone(),
                icon,
                path: item.path.clone(),
                repo_scoped: item.repo_scoped,
            });
        }
    }
    out
}
/// The catalog-side gate for a manifest-declared item icon: accepted only
/// when it plausibly is inline SVG (`<svg` after trimming) and within
/// [`MAX_SIDEBAR_ICON_LEN`]. Returns the trimmed markup to pass through, or
/// None to fall back to the client's default icon. Real XSS hardening lives
/// client-side (`web/src/utils/pluginIcon.ts`) — this only keeps junk and
/// oversized payloads out of `/api/plugins`.
fn accept_item_icon(icon: Option<&str>) -> Option<String> {
    let trimmed = icon?.trim();
    if !trimmed.is_empty() && trimmed.len() <= MAX_SIDEBAR_ICON_LEN && trimmed.starts_with("<svg") {
        Some(trimmed.to_string())
    } else {
        None
    }
}

/// Whether a plugin-declared UI-panel path is safe for the host to embed.
///
/// The host renders the panel in a same-origin iframe, so the path must be
/// a server-absolute path under the plugin-owned `/plugin-api/` prefix and
/// nothing else. This rejects:
/// - external / protocol-relative targets (`https://…`, `//evil.test`) —
///   a plugin must not point the iframe off-origin,
/// - any path outside `/plugin-api/` (e.g. the authenticated `/api/*`
///   surface),
/// - `..` traversal segments that could climb out of the prefix, and
/// - backslashes, which a browser normalizes to `/` when resolving the
///   iframe `src` — so `/plugin-api/..\..\api` would slip past a slash-only
///   `..` check yet resolve to `/api`. We split only on `/`, so reject `\`
///   outright rather than try to model the browser's normalization.
fn is_valid_panel_path(path: &str) -> bool {
    path.starts_with("/plugin-api/")
        && !path.starts_with("//")
        && !path.contains("://")
        && !path.contains('\\')
        && !path.split('/').any(|seg| seg == "..")
}

/// Read the per-plugin config block to hand a plugin's `init`.
///
/// Looks up `plugins.<name>.config` in `<dataDir>/config.json` (the
/// `config.json` sitting beside the `plugins/` directory) and returns it
/// serialized as a JSON string. Returns `"{}"` when the file is absent,
/// unreadable, not valid JSON, or has no `config` entry for this plugin —
/// every failure is non-fatal so a missing or malformed config file never
/// stops plugins from loading; the plugin sees an empty config and decides
/// what to do.
///
/// Deliberately generic: core never interprets the contents. The shape of
/// the `config` object is entirely the plugin's contract (e.g. the public
/// API plugin's `{ "keys": [...] }`).
fn read_plugin_config(plugins_dir: &Path, name: &str) -> String {
    let Some(data_dir) = plugins_dir.parent() else {
        return "{}".to_string();
    };
    let path = data_dir.join("config.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        // Absent config.json is the common case, not an error.
        Err(_) => return "{}".to_string(),
    };
    let root: serde_json::Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            warn!("Ignoring malformed {}: {e}", path.display());
            return "{}".to_string();
        }
    };
    root.get("plugins")
        .and_then(|p| p.get(name))
        .and_then(|p| p.get("config"))
        .map(|c| c.to_string())
        .unwrap_or_else(|| "{}".to_string())
}

/// Match an `http_routes` declaration against a concrete request.
///
/// A declaration is `"<METHOD> <PATH_PATTERN>"`, e.g.
/// `"GET /plugin-api/cards/:id"`. `METHOD` may be `*` to match any
/// method. The path pattern uses the same `:param` segment syntax as
/// the router, plus a trailing `*` / `*name` catch-all segment that
/// matches the (possibly empty) remainder of the path. On a match,
/// returns the captured path params (`:id` → value, `*rest` → the
/// joined remainder under key `rest`, or `*`); on no match, `None`.
fn match_http_route(decl: &str, method: &str, path: &str) -> Option<BTreeMap<String, String>> {
    let decl = decl.trim();
    let mut it = decl.splitn(2, char::is_whitespace);
    let first = it.next()?.trim();
    let (method_pat, path_pat) = match it.next() {
        Some(rest) => (first, rest.trim()),
        None => ("*", first),
    };

    if method_pat != "*" && !method_pat.eq_ignore_ascii_case(method) {
        return None;
    }

    let pat_segs: Vec<&str> = path_pat.split('/').filter(|s| !s.is_empty()).collect();
    let req_segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    let mut params = BTreeMap::new();
    let mut i = 0;
    while i < pat_segs.len() {
        let ps = pat_segs[i];
        if let Some(name) = ps.strip_prefix('*') {
            // Catch-all: consumes the remainder of the request path.
            let key = if name.is_empty() { "*" } else { name };
            params.insert(key.to_string(), req_segs[i..].join("/"));
            return Some(params);
        }
        if i >= req_segs.len() {
            return None;
        }
        if let Some(name) = ps.strip_prefix(':') {
            params.insert(name.to_string(), req_segs[i].to_string());
        } else if ps != req_segs[i] {
            return None;
        }
        i += 1;
    }

    if req_segs.len() != pat_segs.len() {
        return None;
    }
    Some(params)
}

/// Turn a plugin's `Verdict::Allow` payload into an HTTP outcome.
///
/// Parses the payload as a [`PluginHttpResponse`]. A string `body` is
/// sent verbatim; any other JSON value is serialized to JSON text with
/// `content-type: application/json` defaulted unless the plugin already
/// set one. A `null` body yields an empty body. A payload that doesn't
/// deserialize is a plugin bug and maps to a 500.
fn verdict_to_outcome(payload: serde_json::Value, plugin: &str) -> PluginHttpOutcome {
    let resp: PluginHttpResponse = match serde_json::from_value(payload) {
        Ok(r) => r,
        Err(e) => {
            warn!("Plugin '{plugin}' returned malformed http response: {e}");
            return error_outcome(500, "plugin returned a malformed response");
        }
    };

    let mut headers: Vec<(String, String)> = resp
        .headers
        .into_iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v))
        .collect();
    let has_content_type = headers.iter().any(|(k, _)| k == "content-type");

    let body = match resp.body {
        serde_json::Value::Null => Vec::new(),
        serde_json::Value::String(s) => s.into_bytes(),
        other => {
            if !has_content_type {
                headers.push(("content-type".to_string(), "application/json".to_string()));
            }
            serde_json::to_vec(&other).unwrap_or_default()
        }
    };

    PluginHttpOutcome::Served {
        status: resp.status,
        headers,
        body,
    }
}

/// Build a JSON `{"error": ...}` HTTP outcome with the given status.
fn error_outcome(status: u16, message: &str) -> PluginHttpOutcome {
    PluginHttpOutcome::Served {
        status,
        headers: vec![("content-type".to_string(), "application/json".to_string())],
        body: serde_json::json!({ "error": message })
            .to_string()
            .into_bytes(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A `PluginInstance` whose wasm is the minimal empty module. Pool
    /// checkout/checkin/growth never call into the guest, so an empty module
    /// is enough to exercise the pool's bookkeeping with real `Plugin`s.
    fn stub_instance() -> PluginInstance {
        // wasm magic + version: `(module)`.
        let empty_wasm: &[u8] = &[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        let plugin = Plugin::new(
            ExtismManifest::new([Wasm::data(empty_wasm.to_vec())]),
            Vec::new(),
            true,
        )
        .expect("empty module loads");
        PluginInstance {
            cell: Mutex::new(PluginCell {
                plugin,
                name: "stub".into(),
                plugins_dir: std::env::temp_dir(),
                rebuild: Box::new(|| Err(anyhow::anyhow!("stub: no rebuild"))),
                stats: Arc::new(PluginRuntimeStats::default()),
            }),
            invocation: Arc::new(std::sync::RwLock::new(None)),
            user: Arc::new(std::sync::RwLock::new(None)),
        }
    }

    fn stub_pool(cap: usize, builds: Arc<std::sync::atomic::AtomicUsize>) -> Arc<PluginPool> {
        PluginPool::new(
            cap,
            stub_instance(),
            Arc::new(move || {
                builds.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(stub_instance())
            }),
        )
    }

    /// Default (cap 1): a second checkout waits for the first to check in —
    /// exactly the pre-pool serialized behaviour.
    #[tokio::test]
    async fn pool_cap_one_serializes() {
        let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pool = stub_pool(1, builds.clone());
        let held = pool.checkout().await;
        let second = tokio::time::timeout(Duration::from_millis(50), pool.checkout()).await;
        assert!(
            second.is_err(),
            "cap-1 pool must not hand out a second instance"
        );
        drop(held);
        let after = tokio::time::timeout(Duration::from_millis(200), pool.checkout()).await;
        assert!(after.is_ok(), "check-in must release the waiter");
        assert_eq!(
            builds.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "cap 1 never grows"
        );
    }

    /// Opt-in (cap 2): contention builds a second instance — concurrent
    /// checkouts hold two distinct instances — and the pool reuses them
    /// afterwards instead of building more.
    #[tokio::test]
    async fn pool_grows_on_contention_and_reuses() {
        let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pool = stub_pool(2, builds.clone());
        let a = pool.checkout().await;
        let b = pool.checkout().await; // contended -> grows
        assert_eq!(builds.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(
            !Arc::ptr_eq(&a.instance(), &b.instance()),
            "concurrent checkouts must hold distinct instances"
        );
        // Cap reached: a third checkout waits.
        let third = tokio::time::timeout(Duration::from_millis(50), pool.checkout()).await;
        assert!(
            third.is_err(),
            "cap-2 pool must not hand out a third instance"
        );
        drop(a);
        drop(b);
        // Reuse, not growth.
        let c = pool.checkout().await;
        let d = pool.checkout().await;
        assert_eq!(
            builds.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "idle instances are reused"
        );
        drop(c);
        drop(d);
    }

    /// A failed growth build falls back to waiting for an existing instance
    /// instead of failing the dispatch.
    #[tokio::test]
    async fn pool_build_failure_falls_back_to_waiting() {
        let (failed, attempted) = tokio::sync::oneshot::channel();
        let failed = std::sync::Mutex::new(Some(failed));
        let pool = PluginPool::new(
            2,
            stub_instance(),
            Arc::new(move || {
                failed.lock().unwrap().take().unwrap().send(()).unwrap();
                Err(anyhow::anyhow!("boom"))
            }),
        );
        let held = pool.checkout().await;
        let original = held.instance();
        let waiter = {
            let pool = pool.clone();
            tokio::spawn(async move { pool.checkout().await })
        };
        tokio::time::timeout(Duration::from_secs(5), attempted)
            .await
            .expect("growth was never attempted")
            .unwrap();
        assert!(!waiter.is_finished(), "failed build must wait, not error");
        drop(held);
        let got = tokio::time::timeout(Duration::from_millis(500), waiter)
            .await
            .expect("waiter never got the returned instance")
            .unwrap();
        assert!(
            Arc::ptr_eq(&original, &got.instance()),
            "waiter must reuse the returned instance"
        );
    }

    /// Each pooled instance owns its context slots — landing a context on one
    /// never shows up on the other. This is the invariant that makes
    /// concurrent scoped dispatch safe.
    #[tokio::test]
    async fn pool_instances_have_isolated_context_slots() {
        let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pool = stub_pool(2, builds.clone());
        let a = pool.checkout().await;
        let b = pool.checkout().await;
        *a.instance().user.write().unwrap() = Some(super::super::host::UserContext {
            user_id: "u1".into(),
            folder_id: None,
            project_id: None,
            session_id: None,
        });
        assert!(
            b.instance().user.read().unwrap().is_none(),
            "context landed on one instance must be invisible on the other"
        );
        *a.instance().user.write().unwrap() = None;
    }

    /// The manifest `concurrency` field parses, defaults to None, and
    /// unknown manifest fields stay tolerated — the compatibility story for
    /// plugins declaring `concurrency` on cores that predate it.
    #[test]
    fn manifest_concurrency_parses_and_unknown_fields_ignored() {
        let m: PluginManifest = serde_json::from_str(
            r#"{"description":"d","version":"1","repository":"r","hooks":[],"concurrency":4}"#,
        )
        .unwrap();
        assert_eq!(m.concurrency, Some(4));
        let m: PluginManifest = serde_json::from_str(
            r#"{"description":"d","version":"1","repository":"r","hooks":[],"some_future_field":true}"#,
        )
        .unwrap();
        assert_eq!(m.concurrency, None);
    }

    /// The hook allowlist is a security boundary (see the doc comment on
    /// `ALLOWED_HOOKS`): only hooks listed here ever run plugin code.
    /// Pin the load-bearing properties so an accidental edit — a
    /// duplicate, or dropping a hook a feature depends on — fails here
    /// rather than silently changing what plugins can intercept.
    #[test]
    fn allowed_hooks_pinned() {
        // No duplicates.
        let mut seen = std::collections::HashSet::new();
        for h in ALLOWED_HOOKS {
            assert!(seen.insert(*h), "duplicate hook in ALLOWED_HOOKS: {h}");
        }
        // Hooks the codebase dispatches must be present.
        for required in [
            "card.create.before",
            "card.step.after",
            "card.update.before",
            "card.priorities.list",
            "http.request.before",
            "mcp.tool.call.before",
            "mcp.tool.invoke",
            "provider.interrupt",
            "provider.models",
            "provider.register",
            "provider.send",
            "question.pending",
            "session.agent.ended",
            "session.message.before",
            "session.prehatch.cancel",
            "session.reference.resolve",
            "timer.tick",
            "todo",
            "worker.blocked",
        ] {
            assert!(
                ALLOWED_HOOKS.contains(&required),
                "ALLOWED_HOOKS is missing dispatched hook '{required}'"
            );
        }
        // The hook constants and the allowlist agree.
        assert!(ALLOWED_HOOKS.contains(&HTTP_REQUEST_HOOK));
        assert!(ALLOWED_HOOKS.contains(&PROVIDER_REGISTER_HOOK));
        assert!(ALLOWED_HOOKS.contains(&PROVIDER_SEND_HOOK));
        assert!(ALLOWED_HOOKS.contains(&PROVIDER_MODELS_HOOK));
        assert!(ALLOWED_HOOKS.contains(&crate::plugin::hooks::TIMER_TICK_HOOK));
        assert!(ALLOWED_HOOKS.contains(&PROVIDER_INTERRUPT_HOOK));
        assert!(ALLOWED_HOOKS.contains(&crate::plugin::hooks::TERMINAL_HOST_RESOLVE_HOOK));
        assert!(ALLOWED_HOOKS.contains(&crate::plugin::hooks::TERMINAL_HOSTS_LIST_HOOK));
    }

    #[test]
    fn allowed_permissions_pinned() {
        let mut seen = std::collections::HashSet::new();
        for p in ALLOWED_PERMISSIONS {
            assert!(
                seen.insert(*p),
                "duplicate permission in ALLOWED_PERMISSIONS: {p}"
            );
        }
        for required in [
            "register_provider",
            "http_request",
            "data_store",
            "provide_mcp_tools",
            "project_files_write",
        ] {
            assert!(
                ALLOWED_PERMISSIONS.contains(&required),
                "ALLOWED_PERMISSIONS is missing '{required}'"
            );
        }
    }

    #[test]
    fn canonical_hooks_is_order_and_dup_independent() {
        let a = canonical_hooks(&["http.request.before".into(), "todo".into()]);
        let b = canonical_hooks(&["todo".into(), "http.request.before".into()]);
        assert_eq!(a, b, "hook order must not change the canonical form");
        // Duplicates collapse, so an approval can't be dodged by listing a
        // hook twice.
        let c = canonical_hooks(&["todo".into(), "todo".into(), "http.request.before".into()]);
        assert_eq!(a, c);
        assert_eq!(a, "http.request.before\ntodo");
    }

    fn approval_row(hooks: &str, status: &str) -> crate::db::models::PluginApprovalRow {
        crate::db::models::PluginApprovalRow {
            plugin_id: "api".into(),
            hooks: hooks.into(),
            status: status.into(),
            decided_at: "2026-01-01T00:00:00Z".into(),
        }
    }

    #[test]
    fn resolve_approval_requires_matching_hook_set() {
        let canonical = canonical_hooks(&["http.request.before".into(), "todo".into()]);

        // No stored decision → pending.
        assert_eq!(resolve_approval(None, &canonical), ApprovalState::Pending);

        // Stored approval against the SAME hook set → approved.
        let approved = approval_row(&canonical, APPROVAL_APPROVED);
        assert_eq!(
            resolve_approval(Some(&approved), &canonical),
            ApprovalState::Approved
        );

        // Stored denial against the same hook set → denied.
        let denied = approval_row(&canonical, APPROVAL_DENIED);
        assert_eq!(
            resolve_approval(Some(&denied), &canonical),
            ApprovalState::Denied
        );

        // An approval made against a DIFFERENT (here: larger) hook set must
        // NOT carry over — the plugin drops back to pending. This is the
        // anti-escalation guarantee: a swapped `.wasm` that now also wants
        // `mcp.token.issue.before` can't ride the old grant.
        let escalated = canonical_hooks(&[
            "http.request.before".into(),
            "todo".into(),
            "mcp.token.issue.before".into(),
        ]);
        assert_eq!(
            resolve_approval(Some(&approved), &escalated),
            ApprovalState::Pending,
            "an approval for a different hook set must not apply"
        );
    }

    #[test]
    fn is_safe_plugin_id_accepts_only_bare_lowercase_ids() {
        assert!(is_safe_plugin_id("api"));
        assert!(is_safe_plugin_id("my-plugin_2"));
        // Rejected: empty, traversal, separators, uppercase, dots, spaces.
        assert!(!is_safe_plugin_id(""));
        assert!(!is_safe_plugin_id(".."));
        assert!(!is_safe_plugin_id("../evil"));
        assert!(!is_safe_plugin_id("a/b"));
        assert!(!is_safe_plugin_id("a.wasm"));
        assert!(!is_safe_plugin_id("API"));
        assert!(!is_safe_plugin_id("a b"));
        assert!(!is_safe_plugin_id(&"x".repeat(65)));
    }

    /// A leftover registry `openai-compat.wasm` (now a provider crate) is
    /// skipped at boot but kept on disk; ordinary plugins still load.
    #[tokio::test]
    async fn load_all_skips_wasm_owned_by_a_provider_crate() {
        assert_eq!(
            crate_owned_wasm_id(Path::new("/p/openai-compat.wasm")),
            Some("openai-compat")
        );
        assert_eq!(
            crate_owned_wasm_id(Path::new("/p/ollama.wasm")),
            Some("ollama")
        );
        assert_eq!(
            crate_owned_wasm_id(Path::new("/p/session-control.wasm")),
            None
        );
        assert_eq!(crate_owned_wasm_id(Path::new("/p/my-plugin.wasm")), None);

        let tmp = tempfile::tempdir().unwrap();
        let plugins_dir = tmp.path().join("plugins");
        std::fs::create_dir_all(&plugins_dir).unwrap();
        let leftover = plugins_dir.join("openai-compat.wasm");
        std::fs::write(&leftover, b"\0asm").unwrap();
        let mgr = PluginManager::new(tmp.path(), crate::db::Db::in_memory().unwrap());
        mgr.load_all().await.unwrap();
        assert!(
            !mgr.loaded_plugins()
                .await
                .iter()
                .any(|n| n == "openai-compat")
        );
        assert!(leftover.exists());
    }

    #[tokio::test]
    async fn install_rejects_unsafe_id_without_writing() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::db::Db::in_memory().unwrap();
        let mgr = PluginManager::new(tmp.path(), db);
        let err = mgr.install("../evil", b"\0asm").await.unwrap_err();
        assert!(err.to_string().contains("invalid plugin id"));
        // Nothing was written anywhere under the plugins dir.
        let plugins_dir = tmp.path().join("plugins");
        if plugins_dir.exists() {
            assert_eq!(std::fs::read_dir(&plugins_dir).unwrap().count(), 0);
        }
    }

    #[tokio::test]
    async fn uninstall_rejects_unsafe_id() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::db::Db::in_memory().unwrap();
        let mgr = PluginManager::new(tmp.path(), db);
        let err = mgr.uninstall("../evil").await.unwrap_err();
        assert!(err.to_string().contains("invalid plugin id"));
    }

    #[tokio::test]
    async fn uninstall_unknown_plugin_is_false() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::db::Db::in_memory().unwrap();
        let mgr = PluginManager::new(tmp.path(), db);
        // A valid id that isn't loaded → Ok(false), no error (route maps to 404).
        assert!(!mgr.uninstall("ghost").await.unwrap());
    }

    // ── Plugin-provided MCP tools (Phase A) ─────────────────────────────

    fn manifest_with(
        hooks: &[&str],
        tools: Vec<super::super::hooks::PluginMcpTool>,
    ) -> PluginManifest {
        // Give it the provide_mcp_tools permission whenever it declares tools,
        // so the tool-shape tests aren't tripped by the permission check.
        let permissions = if tools.is_empty() {
            Vec::new()
        } else {
            vec!["provide_mcp_tools".to_string()]
        };
        PluginManifest {
            description: "d".into(),
            version: "1".into(),
            repository: "https://example.test/x".into(),
            hooks: hooks.iter().map(|s| s.to_string()).collect(),
            http_routes: Vec::new(),
            ui_routes: Vec::new(),
            ui_panels: Vec::new(),
            mcp_tools: tools,
            sidebar_items: Vec::new(),
            project_items: Vec::new(),
            session_items: Vec::new(),
            folder_items: Vec::new(),
            permissions,
            call_timeout_secs: None,
            concurrency: None,
            settings: Vec::new(),
            stability: Default::default(),
        }
    }

    fn tool(name: &str) -> super::super::hooks::PluginMcpTool {
        super::super::hooks::PluginMcpTool {
            name: name.into(),
            description: "does a thing".into(),
            input_schema: serde_json::json!({ "type": "object" }),
            worker_allowed: false,
        }
    }

    #[test]
    fn resolve_worker_allowed_denies_by_default_for_a_session_control_plugin() {
        let perms = vec!["session_control".to_string()];
        assert!(!resolve_worker_allowed(&perms, false));
    }

    #[test]
    fn resolve_worker_allowed_honours_per_tool_override() {
        let perms = vec!["session_control".to_string()];
        assert!(resolve_worker_allowed(&perms, true));
    }

    #[test]
    fn resolve_worker_allowed_true_when_plugin_holds_no_forbidden_permission() {
        let perms = vec!["provide_mcp_tools".to_string(), "data_store".to_string()];
        assert!(resolve_worker_allowed(&perms, false));
    }

    #[test]
    fn validate_mcp_tools_ok_with_invoke_hook() {
        let m = manifest_with(&["mcp.tool.invoke"], vec![tool("do_thing")]);
        assert!(validate_mcp_tools("p", &m).is_ok());
        // No tools at all is always fine, hook or not.
        assert!(validate_mcp_tools("p", &manifest_with(&[], vec![])).is_ok());
    }

    #[test]
    fn validate_mcp_tools_requires_invoke_hook() {
        let m = manifest_with(&["http.request.before"], vec![tool("do_thing")]);
        let err = validate_mcp_tools("p", &m).unwrap_err().to_string();
        assert!(err.contains("mcp.tool.invoke"), "got: {err}");
    }

    #[test]
    fn validate_mcp_tools_rejects_bad_name_and_empty_desc() {
        let bad_name = manifest_with(&["mcp.tool.invoke"], vec![tool("Bad-Name")]);
        assert!(
            validate_mcp_tools("p", &bad_name)
                .unwrap_err()
                .to_string()
                .contains("invalid name")
        );
        let mut blank = tool("ok_name");
        blank.description = "  ".into();
        let m = manifest_with(&["mcp.tool.invoke"], vec![blank]);
        assert!(
            validate_mcp_tools("p", &m)
                .unwrap_err()
                .to_string()
                .contains("empty description")
        );
    }

    #[test]
    fn validate_mcp_tools_requires_provide_permission() {
        // Tools + invoke hook but no `provide_mcp_tools` permission → reject.
        let mut m = manifest_with(&["mcp.tool.invoke"], vec![tool("do_thing")]);
        m.permissions.clear();
        let err = validate_mcp_tools("p", &m).unwrap_err().to_string();
        assert!(err.contains("provide_mcp_tools"), "got: {err}");
    }

    #[test]
    fn accept_item_icon_gates_shape_and_size() {
        // Plausible inline SVG passes through, trimmed.
        let svg = "  <svg viewBox=\"0 0 24 24\"><path d=\"M0 0h24\"/></svg>  ";
        assert_eq!(
            accept_item_icon(Some(svg)).as_deref(),
            Some(svg.trim()),
            "valid svg accepted"
        );
        // Missing / blank / non-SVG / oversized all fall back to None.
        assert_eq!(accept_item_icon(None), None);
        assert_eq!(accept_item_icon(Some("   ")), None);
        assert_eq!(accept_item_icon(Some("<img src=x>")), None);
        assert_eq!(
            accept_item_icon(Some("iVBORw0KGgo=")),
            None,
            "base64 png rejected"
        );
        let huge = format!("<svg>{}</svg>", "x".repeat(MAX_SIDEBAR_ICON_LEN));
        assert_eq!(accept_item_icon(Some(&huge)), None, "oversized rejected");
    }

    fn setting(key: &str) -> crate::plugin::settings::SettingField {
        crate::plugin::settings::SettingField {
            key: key.into(),
            title: "A setting".into(),
            description: None,
            required: false,
            kind: FieldKind::String {
                secret: false,
                default: None,
                placeholder: None,
            },
        }
    }

    #[test]
    fn validate_settings_accepts_well_formed_and_empty() {
        let mut m = manifest_with(&[], vec![]);
        assert!(validate_settings("p", &m).is_ok());
        m.settings = vec![setting("base_url"), setting("api_key")];
        assert!(validate_settings("p", &m).is_ok());
    }

    #[test]
    fn validate_settings_rejects_bad_key_dup_key_and_blank_title() {
        let mut m = manifest_with(&[], vec![]);
        m.settings = vec![setting("Bad-Key")];
        let err = validate_settings("p", &m).unwrap_err().to_string();
        assert!(err.contains("invalid key"), "got: {err}");

        m.settings = vec![setting("api_key"), setting("api_key")];
        let err = validate_settings("p", &m).unwrap_err().to_string();
        assert!(err.contains("duplicate setting key"), "got: {err}");

        let mut blank = setting("ok_key");
        blank.title = "  ".into();
        m.settings = vec![blank];
        let err = validate_settings("p", &m).unwrap_err().to_string();
        assert!(err.contains("empty title"), "got: {err}");
    }

    #[test]
    fn validate_settings_rejects_optionless_enum_and_field_flood() {
        let mut m = manifest_with(&[], vec![]);
        let mut e = setting("mode");
        e.kind = FieldKind::Enum {
            options: vec![],
            default: None,
        };
        m.settings = vec![e];
        let err = validate_settings("p", &m).unwrap_err().to_string();
        assert!(err.contains("no options"), "got: {err}");

        m.settings = (0..MAX_SETTINGS_FIELDS + 1)
            .map(|i| setting(&format!("k{i}")))
            .collect();
        let err = validate_settings("p", &m).unwrap_err().to_string();
        assert!(err.contains("max"), "got: {err}");
    }

    #[test]
    fn canonical_grant_is_backward_compatible_and_permission_sensitive() {
        let hooks = vec!["http.request.before".to_string()];
        // No permissions → identical to the old hooks-only canonical, so
        // pre-permissions approvals still match.
        assert_eq!(canonical_grant(&hooks, &[]), canonical_hooks(&hooks));
        // Adding a permission changes the fingerprint (forces a re-prompt)...
        let with_perm = canonical_grant(&hooks, &["session_read".to_string()]);
        assert_ne!(with_perm, canonical_hooks(&hooks));
        // ...but is order/dup independent.
        assert_eq!(
            canonical_grant(&hooks, &["session_read".into(), "broadcast".into()]),
            canonical_grant(
                &hooks,
                &[
                    "broadcast".into(),
                    "session_read".into(),
                    "broadcast".into()
                ]
            ),
        );
    }

    #[tokio::test]
    async fn invoke_mcp_tool_unowned_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::db::Db::in_memory().unwrap();
        let mgr = PluginManager::new(tmp.path(), db);
        // No plugins loaded → no plugin owns the tool → None (caller falls
        // back to core dispatch). And the catalog of plugin tools is empty.
        assert!(
            mgr.invoke_mcp_tool("anything", serde_json::json!({}), serde_json::json!({}))
                .await
                .is_none()
        );
        assert!(mgr.mcp_tools().await.is_empty());
    }

    #[tokio::test]
    async fn uninstall_removes_wasm_and_clears_state() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::db::Db::in_memory().unwrap();
        // Seed an approval and a setting for a plugin id that isn't actually
        // loaded; uninstall should only touch them once it has removed a
        // loaded instance, so first confirm an unloaded id leaves them intact.
        db.set_plugin_approval("demo", "todo", APPROVAL_APPROVED)
            .await
            .unwrap();
        db.set_plugin_setting("demo", "k", &serde_json::json!("v"))
            .await
            .unwrap();
        let mgr = PluginManager::new(tmp.path(), db.clone());

        // No loaded plugin named `demo` → false, and the seeded rows survive
        // (we don't clear state for a plugin that was never installed here).
        assert!(!mgr.uninstall("demo").await.unwrap());
        assert!(db.get_plugin_approval_blocking("demo").unwrap().is_some());
        assert_eq!(
            db.list_plugin_settings("demo").await.unwrap().len(),
            1,
            "settings for an un-removed plugin must be left alone"
        );
    }

    #[tokio::test]
    async fn install_rejects_invalid_wasm_without_persisting() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::db::Db::in_memory().unwrap();
        let mgr = PluginManager::new(tmp.path(), db);
        // Bytes that aren't a loadable module: load fails BEFORE the file is
        // written, so no demo.wasm is left behind and nothing is loaded.
        let err = mgr.install("demo", b"not a wasm module").await.unwrap_err();
        assert!(!err.to_string().is_empty());
        assert!(!tmp.path().join("plugins").join("demo.wasm").exists());
        assert!(mgr.wasm_plugins().await.is_empty());
    }

    #[tokio::test]
    async fn resolve_authed_scope_maps_session_header_to_folder() {
        use crate::db::models::{NewFolder, NewSession};
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::db::Db::in_memory().unwrap();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "Repo".into(),
            path: tmp.path().to_string_lossy().to_string(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_session(NewSession {
            id: "s1".into(),
            name: "S".into(),
            folder_id: "f1".into(),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        let mgr = PluginManager::new(tmp.path(), db);

        // A session id resolves to its folder (the scope the host fns read).
        let mut h = BTreeMap::new();
        h.insert("x-peckboard-session-id".to_string(), "s1".to_string());
        let scope = mgr.resolve_authed_scope(&h).await;
        assert_eq!(scope.folder_id.as_deref(), Some("f1"));
        assert_eq!(scope.session_id.as_deref(), Some("s1"));

        // An unknown id yields no scope (the host fns then refuse a folder
        // call) rather than leaking a default folder.
        let mut bad = BTreeMap::new();
        bad.insert("x-peckboard-session-id".to_string(), "nope".to_string());
        assert!(mgr.resolve_authed_scope(&bad).await.folder_id.is_none());

        // No scope header at all → empty scope.
        let none = mgr.resolve_authed_scope(&BTreeMap::new()).await;
        assert!(none.folder_id.is_none() && none.session_id.is_none());
        // A Folders-page item names its folder directly — no project, no
        // session to borrow scope from.
        let mut fh = BTreeMap::new();
        fh.insert("x-peckboard-folder-id".to_string(), "f1".to_string());
        let fscope = mgr.resolve_authed_scope(&fh).await;
        assert_eq!(fscope.folder_id.as_deref(), Some("f1"));
        assert!(fscope.project_id.is_none() && fscope.session_id.is_none());

        // An unknown folder id is not taken at face value either.
        let mut bad_folder = BTreeMap::new();
        bad_folder.insert("x-peckboard-folder-id".to_string(), "nope".to_string());
        assert!(
            mgr.resolve_authed_scope(&bad_folder)
                .await
                .folder_id
                .is_none()
        );

        // The more specific header wins when both are present.
        let mut both = BTreeMap::new();
        both.insert("x-peckboard-session-id".to_string(), "s1".to_string());
        both.insert("x-peckboard-folder-id".to_string(), "f1".to_string());
        assert_eq!(
            mgr.resolve_authed_scope(&both).await.session_id.as_deref(),
            Some("s1")
        );
    }

    #[test]
    fn status_label_maps_state_and_init_error() {
        assert_eq!(status_label(&ApprovalState::Pending, &None), "pending");
        assert_eq!(status_label(&ApprovalState::Denied, &None), "denied");
        assert_eq!(status_label(&ApprovalState::Approved, &None), "approved");
        // Approved but the deferred init failed → init_failed, not approved.
        assert_eq!(
            status_label(&ApprovalState::Approved, &Some("boom".into())),
            "init_failed"
        );
    }

    #[test]
    fn read_plugin_config_extracts_block_or_defaults_to_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let plugins_dir = data_dir.join("plugins");

        // No config.json at all → "{}".
        assert_eq!(read_plugin_config(&plugins_dir, "api"), "{}");

        std::fs::write(
            data_dir.join("config.json"),
            r#"{
                "plugins": {
                    "api": { "enabled": true, "config": { "keys": [{ "key": "k1" }] } },
                    "other": { "config": { "x": 1 } }
                }
            }"#,
        )
        .unwrap();

        // The matching plugin's `config` block is returned verbatim (as JSON).
        let got = read_plugin_config(&plugins_dir, "api");
        let v: serde_json::Value = serde_json::from_str(&got).unwrap();
        assert_eq!(v["keys"][0]["key"], "k1");
        // `enabled` is NOT part of `config` — only the inner block is passed.
        assert!(v.get("enabled").is_none());

        // A plugin with no entry → "{}".
        assert_eq!(read_plugin_config(&plugins_dir, "missing"), "{}");

        // Malformed config.json is ignored (non-fatal), yielding "{}".
        std::fs::write(data_dir.join("config.json"), "not json").unwrap();
        assert_eq!(read_plugin_config(&plugins_dir, "api"), "{}");
    }

    #[test]
    fn route_matches_literal_and_method() {
        let p = match_http_route("GET /plugin-api/health", "GET", "/plugin-api/health").unwrap();
        assert!(p.is_empty());
        // Method is case-insensitive.
        assert!(match_http_route("get /plugin-api/health", "GET", "/plugin-api/health").is_some());
        // Wrong method, wrong path → no match.
        assert!(match_http_route("POST /plugin-api/health", "GET", "/plugin-api/health").is_none());
        assert!(match_http_route("GET /plugin-api/health", "GET", "/plugin-api/other").is_none());
    }

    #[test]
    fn route_captures_params() {
        let p =
            match_http_route("GET /plugin-api/cards/:id", "GET", "/plugin-api/cards/42").unwrap();
        assert_eq!(p.get("id").map(String::as_str), Some("42"));
        // Segment count must match for a non-catch-all pattern.
        assert!(
            match_http_route("GET /plugin-api/cards/:id", "GET", "/plugin-api/cards").is_none()
        );
        assert!(
            match_http_route(
                "GET /plugin-api/cards/:id",
                "GET",
                "/plugin-api/cards/42/extra"
            )
            .is_none()
        );
    }

    #[test]
    fn route_method_wildcard_and_catch_all() {
        // `*` method matches anything.
        assert!(match_http_route("* /plugin-api/x", "DELETE", "/plugin-api/x").is_some());
        // Catch-all consumes the remainder.
        let p = match_http_route("* /plugin-api/*rest", "GET", "/plugin-api/a/b/c").unwrap();
        assert_eq!(p.get("rest").map(String::as_str), Some("a/b/c"));
        // Catch-all may match an empty remainder.
        let p = match_http_route("GET /plugin-api/*rest", "GET", "/plugin-api").unwrap();
        assert_eq!(p.get("rest").map(String::as_str), Some(""));
    }

    #[test]
    fn allow_string_body_is_verbatim() {
        let outcome =
            verdict_to_outcome(serde_json::json!({ "status": 201, "body": "hello" }), "p");
        match outcome {
            PluginHttpOutcome::Served {
                status,
                headers,
                body,
            } => {
                assert_eq!(status, 201);
                assert_eq!(body, b"hello");
                // No content-type forced for a string body.
                assert!(!headers.iter().any(|(k, _)| k == "content-type"));
            }
            other => panic!("expected Served, got {other:?}"),
        }
    }

    #[test]
    fn allow_json_body_sets_content_type_and_defaults_status() {
        let outcome = verdict_to_outcome(serde_json::json!({ "body": { "ok": true } }), "p");
        match outcome {
            PluginHttpOutcome::Served {
                status,
                headers,
                body,
            } => {
                assert_eq!(status, 200, "status defaults to 200");
                assert!(
                    headers
                        .iter()
                        .any(|(k, v)| k == "content-type" && v == "application/json")
                );
                let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(v, serde_json::json!({ "ok": true }));
            }
            other => panic!("expected Served, got {other:?}"),
        }
    }

    #[test]
    fn allow_respects_plugin_content_type() {
        let outcome = verdict_to_outcome(
            serde_json::json!({
                "headers": { "Content-Type": "text/plain" },
                "body": { "ignored": "as-json-but-typed-text" }
            }),
            "p",
        );
        if let PluginHttpOutcome::Served { headers, .. } = outcome {
            // Header name is normalized to lowercase, plugin value wins,
            // and we do NOT add a second content-type.
            let cts: Vec<_> = headers
                .iter()
                .filter(|(k, _)| k == "content-type")
                .collect();
            assert_eq!(cts.len(), 1);
            assert_eq!(cts[0].1, "text/plain");
        } else {
            panic!("expected Served");
        }
    }

    #[test]
    fn malformed_response_is_500() {
        // `status` must be a number — a string is malformed.
        let outcome = verdict_to_outcome(serde_json::json!({ "status": "nope" }), "p");
        match outcome {
            PluginHttpOutcome::Served { status, .. } => assert_eq!(status, 500),
            other => panic!("expected Served 500, got {other:?}"),
        }
    }

    #[test]
    fn ui_panel_path_must_stay_under_plugin_api() {
        // The host embeds the panel in a same-origin iframe, so only
        // server-absolute paths under `/plugin-api/` are allowed.
        assert!(is_valid_panel_path("/plugin-api/v1/admin"));
        assert!(is_valid_panel_path("/plugin-api/v1/admin?tab=keys"));

        // Off-origin / protocol-relative targets are rejected.
        assert!(!is_valid_panel_path("https://evil.test/admin"));
        assert!(!is_valid_panel_path("//evil.test/admin"));
        // The plugin-api prefix embedded mid-URL must not sneak through.
        assert!(!is_valid_panel_path("https://evil.test/plugin-api/x"));

        // Paths outside the plugin-owned prefix (incl. the authenticated
        // /api surface) are rejected.
        assert!(!is_valid_panel_path("/api/projects"));
        assert!(!is_valid_panel_path("/plugin-api"));
        assert!(!is_valid_panel_path("plugin-api/v1/admin"));
        assert!(!is_valid_panel_path(""));

        // `..` traversal out of the prefix is rejected.
        assert!(!is_valid_panel_path("/plugin-api/../api/projects"));
        // Backslash traversal is rejected: a browser normalizes `\` to `/`
        // when resolving the iframe src, so this would otherwise resolve to
        // `/api` despite slipping past the slash-only `..` check.
        assert!(!is_valid_panel_path("/plugin-api/..\\..\\api"));
        assert!(!is_valid_panel_path("/plugin-api/\\evil"));
    }
}
