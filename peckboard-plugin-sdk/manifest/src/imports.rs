//! The import surface of the `peckboard:plugin@1.0.0` world, the capability
//! each import needs, and the list of WASI interfaces the runtime links.

use std::collections::BTreeSet;
use std::fmt;

use crate::Capability;

/// WIT package of the plugin contract.
pub const PACKAGE: &str = "peckboard:plugin";
/// WIT package version of the plugin contract.
pub const PACKAGE_VERSION: &str = "1.0.0";

/// Invokes `$callback!` with the full import table. Each entry is
/// `(Variant, rust_method, "interface", "function", capability)` where
/// `capability` is `Some(Capability::X)` or `None` (always allowed).
///
/// The runtime uses it to generate its `HostApi` trait and dispatch, so the
/// table here, the WIT file and the host stay in one list.
#[macro_export]
macro_rules! for_each_import {
    ($callback:ident) => {
        $callback! {
            (StorePut, store_put, "store", "store-put", Some($crate::Capability::Store)),
            (StoreGet, store_get, "store", "store-get", Some($crate::Capability::Store)),
            (StoreList, store_list, "store", "store-list", Some($crate::Capability::Store)),
            (StoreDelete, store_delete, "store", "store-delete", Some($crate::Capability::Store)),
            (StorePutIfAbsent, store_put_if_absent, "store", "store-put-if-absent", Some($crate::Capability::Store)),
            (GetPluginSetting, get_plugin_setting, "settings", "get-plugin-setting", Some($crate::Capability::Settings)),
            (SetPluginSetting, set_plugin_setting, "settings", "set-plugin-setting", Some($crate::Capability::Settings)),
            (HttpRequest, http_request, "http", "http-request", Some($crate::Capability::Http)),
            (Exec, exec, "exec", "exec", Some($crate::Capability::Exec)),
            (ExecAny, exec_any, "exec", "exec-any", Some($crate::Capability::ExecAny)),
            (ListProjectFiles, list_project_files, "files", "list-project-files", Some($crate::Capability::FilesRead)),
            (ReadFile, read_file, "files", "read-file", Some($crate::Capability::FilesRead)),
            (ReadFileBase64, read_file_base64, "files", "read-file-base64", Some($crate::Capability::FilesRead)),
            (WriteFile, write_file, "files", "write-file", Some($crate::Capability::FilesWrite)),
            (ReadPath, read_path, "paths", "read-path", Some($crate::Capability::Paths)),
            (WritePath, write_path, "paths", "write-path", Some($crate::Capability::Paths)),
            (ListPath, list_path, "paths", "list-path", Some($crate::Capability::Paths)),
            (SshProbe, ssh_probe, "ssh", "ssh-probe", Some($crate::Capability::Ssh)),
            (SshExec, ssh_exec, "ssh", "ssh-exec", Some($crate::Capability::Ssh)),
            (SshReadFile, ssh_read_file, "ssh", "ssh-read-file", Some($crate::Capability::Ssh)),
            (SshWriteFile, ssh_write_file, "ssh", "ssh-write-file", Some($crate::Capability::Ssh)),
            (SshKeyList, ssh_key_list, "ssh-keys", "ssh-key-list", Some($crate::Capability::SshKeys)),
            (GetSession, get_session, "sessions-read", "get-session", Some($crate::Capability::SessionsRead)),
            (ListSessions, list_sessions, "sessions-read", "list-sessions", Some($crate::Capability::SessionsRead)),
            (ListSessionsBrief, list_sessions_brief, "sessions-read", "list-sessions-brief", Some($crate::Capability::SessionsRead)),
            (SessionEvents, session_events, "sessions-read", "session-events", Some($crate::Capability::SessionsRead)),
            (ReadSessionEvents, read_session_events, "sessions-read", "read-session-events", Some($crate::Capability::SessionsRead)),
            (ListAllSessions, list_all_sessions, "sessions-read", "list-all-sessions", Some($crate::Capability::SessionsRead)),
            (CreateSession, create_session, "sessions-write", "create-session", Some($crate::Capability::SessionsWrite)),
            (SessionMetaSet, session_meta_set, "sessions-write", "session-meta-set", Some($crate::Capability::SessionsWrite)),
            (SetSessionSystemPrompt, set_session_system_prompt, "sessions-write", "set-session-system-prompt", Some($crate::Capability::SessionsWrite)),
            (DispatchCapture, dispatch_capture, "sessions-write", "dispatch-capture", Some($crate::Capability::SessionsWrite)),
            (ResumeSession, resume_session, "sessions-write", "resume-session", Some($crate::Capability::SessionsWrite)),
            (DeliverMessage, deliver_message, "sessions-write", "deliver-message", Some($crate::Capability::SessionsWrite)),
            (InterruptSession, interrupt_session, "sessions-control", "interrupt-session", Some($crate::Capability::SessionsControl)),
            (TerminateAgent, terminate_agent, "sessions-control", "terminate-agent", Some($crate::Capability::SessionsControl)),
            (ClearSession, clear_session, "sessions-control", "clear-session", Some($crate::Capability::SessionsControl)),
            (SetSessionModel, set_session_model, "sessions-control", "set-session-model", Some($crate::Capability::SessionsControl)),
            (SendMessage, send_message, "sessions-control", "send-message", Some($crate::Capability::SessionsControl)),
            (OrchestrateSend, orchestrate_send, "sessions-orchestrate", "orchestrate-send", Some($crate::Capability::SessionsOrchestrate)),
            (OrchestrateTerminate, orchestrate_terminate, "sessions-orchestrate", "orchestrate-terminate", Some($crate::Capability::SessionsOrchestrate)),
            (OrchestrateCreateSession, orchestrate_create_session, "sessions-orchestrate", "orchestrate-create-session", Some($crate::Capability::SessionsOrchestrate)),
            (OrchestrateSessionState, orchestrate_session_state, "sessions-orchestrate", "orchestrate-session-state", Some($crate::Capability::SessionsOrchestrate)),
            (OrchestrateSetPrompt, orchestrate_set_prompt, "sessions-orchestrate", "orchestrate-set-prompt", Some($crate::Capability::SessionsOrchestrate)),
            (AskUser, ask_user, "questions", "ask-user", Some($crate::Capability::Questions)),
            (GetAnswer, get_answer, "questions", "get-answer", Some($crate::Capability::Questions)),
            (SessionQuestions, session_questions, "questions", "session-questions", Some($crate::Capability::Questions)),
            (AnswerQuestion, answer_question, "questions", "answer-question", Some($crate::Capability::Questions)),
            (ListCards, list_cards, "cards", "list-cards", Some($crate::Capability::Cards)),
            (CreateCard, create_card, "cards", "create-card", Some($crate::Capability::Cards)),
            (UpdateCard, update_card, "cards", "update-card", Some($crate::Capability::Cards)),
            (ListProjects, list_projects, "projects", "list-projects", Some($crate::Capability::Projects)),
            (ListFolders, list_folders, "projects", "list-folders", Some($crate::Capability::Projects)),
            (ListModels, list_models, "models", "list-models", Some($crate::Capability::Models)),
            (BrowserRuns, browser_runs, "browser-runs", "browser-runs", Some($crate::Capability::BrowserRuns)),
            (BrowserRun, browser_run, "browser-runs", "browser-run", Some($crate::Capability::BrowserRuns)),
            (BrowserRunDom, browser_run_dom, "browser-runs", "browser-run-dom", Some($crate::Capability::BrowserRuns)),
            (BrowserRunFrame, browser_run_frame, "browser-runs", "browser-run-frame", Some($crate::Capability::BrowserRuns)),
            (CallerScope, caller_scope, "scope", "caller-scope", None),
            (GrantedNetwork, granted_network, "scope", "granted-network", None),
            (Log, log, "log", "log", None),
        }
    };
}

macro_rules! define_import_enum {
    ($(($variant:ident, $method:ident, $iface:literal, $func:literal, $cap:expr),)*) => {
        /// One host function of the plugin contract.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Import {
            $($variant,)*
        }

        impl Import {
            /// Every import, in contract order.
            pub const ALL: &'static [Import] = &[$(Import::$variant,)*];

            /// WIT interface name (without package), e.g. `sessions-read`.
            pub const fn interface(self) -> &'static str {
                match self { $(Import::$variant => $iface,)* }
            }

            /// WIT function name, e.g. `get-session`.
            pub const fn function(self) -> &'static str {
                match self { $(Import::$variant => $func,)* }
            }

            /// Capability that grants this import; `None` when always allowed.
            pub const fn capability(self) -> Option<Capability> {
                match self { $(Import::$variant => $cap,)* }
            }

            /// Name of the host function this replaces (`store_put`).
            pub const fn legacy_name(self) -> &'static str {
                match self { $(Import::$variant => stringify!($method),)* }
            }
        }
    };
}

for_each_import!(define_import_enum);

impl Import {
    /// Look up an import by interface and function name.
    pub fn find(interface: &str, function: &str) -> Option<Import> {
        Import::ALL
            .iter()
            .copied()
            .find(|i| i.interface() == interface && i.function() == function)
    }

    /// Fully qualified instance name, e.g. `peckboard:plugin/store@1.0.0`.
    pub fn instance_name(self) -> String {
        instance_name(self.interface())
    }
}

impl fmt::Display for Import {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.interface(), self.function())
    }
}

/// Fully qualified instance name for a contract interface.
pub fn instance_name(interface: &str) -> String {
    format!("{PACKAGE}/{interface}@{PACKAGE_VERSION}")
}

/// Contract interfaces, in contract order, without duplicates.
pub fn interfaces() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for i in Import::ALL {
        if !out.contains(&i.interface()) {
            out.push(i.interface());
        }
    }
    out
}

/// WASI 0.2 interfaces the runtime links (any `0.2.x` version). Clocks,
/// random and stdout / stderr (to the log) work; environment, exit, stdin,
/// terminals and filesystem are deny-all shims (no variables, exit ends the
/// call, empty stdin, no preopened directories). `wasi:sockets` and
/// `wasi:http` are never linked.
pub const LINKABLE_WASI: &[&str] = &[
    "wasi:clocks/wall-clock",
    "wasi:clocks/monotonic-clock",
    "wasi:random/random",
    "wasi:random/insecure",
    "wasi:random/insecure-seed",
    "wasi:io/error",
    "wasi:io/poll",
    "wasi:io/streams",
    "wasi:cli/stdout",
    "wasi:cli/stderr",
    "wasi:cli/stdin",
    "wasi:cli/environment",
    "wasi:cli/exit",
    "wasi:cli/terminal-input",
    "wasi:cli/terminal-output",
    "wasi:cli/terminal-stdin",
    "wasi:cli/terminal-stdout",
    "wasi:cli/terminal-stderr",
    "wasi:filesystem/types",
    "wasi:filesystem/preopens",
];

/// Every linkable import name pattern: the contract's instance names plus
/// `LINKABLE_WASI` entries with an `@0.2.x` version.
pub fn linkable_import_names() -> Vec<String> {
    let mut out: Vec<String> = interfaces().into_iter().map(instance_name).collect();
    out.extend(LINKABLE_WASI.iter().map(|w| format!("{w}@0.2.x")));
    out
}

/// How a component import name is classified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportKind {
    /// A contract interface (`peckboard:plugin/<interface>@1.0.0`).
    Contract(&'static str),
    /// A linked WASI 0.2 interface.
    Wasi(&'static str),
}

/// Classify a component-level import name; `None` when it is not linkable.
pub fn classify_import(name: &str) -> Option<ImportKind> {
    let (path, version) = name.split_once('@')?;
    if let Some(iface) = path.strip_prefix("peckboard:plugin/") {
        if version != PACKAGE_VERSION {
            return None;
        }
        return interfaces()
            .into_iter()
            .find(|i| *i == iface)
            .map(ImportKind::Contract);
    }
    let minor_ok = version
        .strip_prefix("0.2.")
        .is_some_and(|patch| !patch.is_empty() && patch.chars().all(|c| c.is_ascii_digit()));
    if !minor_ok {
        return None;
    }
    LINKABLE_WASI
        .iter()
        .copied()
        .find(|w| *w == path)
        .map(ImportKind::Wasi)
}

/// One component-level import and, for instances, the functions it uses.
/// `peck-plugin check` and the runtime fill it the same way: `functions`
/// holds the function exports of an imported instance, `other_items` every
/// other item of it (types, resources, nested instances), or the marker
/// [`NOT_AN_INSTANCE`] when the import is not an instance at all.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EffectiveImport {
    /// Import name, e.g. `peckboard:plugin/store@1.0.0`.
    pub name: String,
    /// Function names the component uses from that instance.
    pub functions: Vec<String>,
    /// Items of the instance that are not functions.
    pub other_items: Vec<String>,
}

/// `other_items` marker of an import that is not an instance.
pub const NOT_AN_INSTANCE: &str = "(not an instance)";

/// Why an import is refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ImportViolation {
    /// The import is not one the runtime links (for example `wasi:sockets`).
    #[error("import '{0}' is not linkable")]
    NotLinkable(String),
    /// A function the contract interface does not have.
    #[error("import '{name}' has no function '{function}'")]
    UnknownFunction { name: String, function: String },
    /// A contract import with an item that is not a function (a type, a
    /// resource, a nested instance) or that is not an instance at all: the
    /// contract interfaces export functions only.
    #[error("import '{name}' has item '{item}', which is not a function of the contract")]
    NotAFunction { name: String, item: String },
    /// A function whose capability the manifest does not request.
    #[error(
        "import '{name}#{function}' needs capability '{capability}', which the manifest does not request"
    )]
    NotRequested {
        name: String,
        function: String,
        capability: Capability,
    },
    /// A function of a capability the manifest marks `hooks_only`.
    #[error(
        "import '{name}#{function}' belongs to capability '{capability}', which the manifest marks hooks_only (hook payloads only, no host functions)"
    )]
    HooksOnly {
        name: String,
        function: String,
        capability: Capability,
    },
}

/// Check effective imports against the linkable set and the requested
/// capabilities; functions of a `hooks_only` capability are refused too.
/// Returns every violation (empty when the imports are fine).
pub fn check_effective_imports(
    imports: &[EffectiveImport],
    requested: &BTreeSet<Capability>,
    hooks_only: &BTreeSet<Capability>,
) -> Vec<ImportViolation> {
    let mut out = Vec::new();
    for imp in imports {
        match classify_import(&imp.name) {
            None => out.push(ImportViolation::NotLinkable(imp.name.clone())),
            Some(ImportKind::Wasi(_)) => {}
            Some(ImportKind::Contract(iface)) => {
                for item in &imp.other_items {
                    out.push(ImportViolation::NotAFunction {
                        name: imp.name.clone(),
                        item: item.clone(),
                    });
                }
                for f in &imp.functions {
                    match Import::find(iface, f) {
                        None => out.push(ImportViolation::UnknownFunction {
                            name: imp.name.clone(),
                            function: f.clone(),
                        }),
                        Some(i) => match i.capability() {
                            Some(cap) if !requested.contains(&cap) => {
                                out.push(ImportViolation::NotRequested {
                                    name: imp.name.clone(),
                                    function: f.clone(),
                                    capability: cap,
                                })
                            }
                            Some(cap) if hooks_only.contains(&cap) => {
                                out.push(ImportViolation::HooksOnly {
                                    name: imp.name.clone(),
                                    function: f.clone(),
                                    capability: cap,
                                })
                            }
                            _ => {}
                        },
                    }
                }
            }
        }
    }
    out
}

/// Effective imports as `interface#function` names of the contract (WASI
/// imports left out), in contract order: what `peck-plugin check` reports.
pub fn contract_functions(imports: &[EffectiveImport]) -> Vec<Import> {
    let mut out: Vec<Import> = Vec::new();
    for imp in imports {
        if let Some(ImportKind::Contract(iface)) = classify_import(&imp.name) {
            out.extend(imp.functions.iter().filter_map(|f| Import::find(iface, f)));
        }
    }
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_matches_wit_file() {
        let wit = include_str!("../../wit/plugin.wit");
        let mut in_wit = Vec::new();
        let mut current: Option<&str> = None;
        for line in wit.lines().map(str::trim) {
            if let Some(rest) = line.strip_prefix("interface ") {
                current = Some(rest.trim_end_matches(" {"));
            } else if line == "}" {
                current = None;
            } else if let (Some(iface), Some((func, _))) = (current, line.split_once(": func(")) {
                in_wit.push((iface.to_string(), func.to_string()));
            }
        }
        let table: Vec<(String, String)> = Import::ALL
            .iter()
            .map(|i| (i.interface().to_string(), i.function().to_string()))
            .collect();
        assert_eq!(in_wit, table);
        // 56 kept host functions, the three path functions, `log` and
        // `granted-network`.
        assert_eq!(Import::ALL.len(), 61);
    }

    #[test]
    fn classify() {
        assert_eq!(
            classify_import("peckboard:plugin/store@1.0.0"),
            Some(ImportKind::Contract("store"))
        );
        assert_eq!(classify_import("peckboard:plugin/store@2.0.0"), None);
        assert_eq!(classify_import("peckboard:plugin/nope@1.0.0"), None);
        assert_eq!(
            classify_import("wasi:cli/stderr@0.2.6"),
            Some(ImportKind::Wasi("wasi:cli/stderr"))
        );
        assert_eq!(classify_import("wasi:sockets/tcp@0.2.6"), None);
        assert_eq!(classify_import("wasi:http/outgoing-handler@0.2.6"), None);
        assert_eq!(classify_import("wasi:cli/stderr@0.3.0"), None);
        assert_eq!(classify_import("wasi:cli/stderr"), None);
    }

    #[test]
    fn check_reports_unrequested_and_unknown() {
        let requested: BTreeSet<_> = [Capability::Store].into();
        let imports = vec![
            EffectiveImport {
                name: "peckboard:plugin/store@1.0.0".into(),
                functions: vec!["store-put".into(), "store-nuke".into()],
                ..Default::default()
            },
            EffectiveImport {
                name: "peckboard:plugin/cards@1.0.0".into(),
                functions: vec!["list-cards".into()],
                ..Default::default()
            },
            EffectiveImport {
                name: "peckboard:plugin/log@1.0.0".into(),
                functions: vec!["log".into()],
                ..Default::default()
            },
            EffectiveImport {
                name: "wasi:sockets/tcp@0.2.0".into(),
                functions: vec![],
                ..Default::default()
            },
        ];
        let v = check_effective_imports(&imports, &requested, &BTreeSet::new());
        assert_eq!(v.len(), 3, "{v:?}");
        assert!(matches!(v[0], ImportViolation::UnknownFunction { .. }));
        assert!(matches!(
            v[1],
            ImportViolation::NotRequested {
                capability: Capability::Cards,
                ..
            }
        ));
        assert!(matches!(v[2], ImportViolation::NotLinkable(_)));
    }

    #[test]
    fn contract_imports_hold_functions_only() {
        let requested: BTreeSet<_> = [Capability::Store].into();
        let imports = vec![
            EffectiveImport {
                name: "peckboard:plugin/store@1.0.0".into(),
                functions: vec!["store-get".into()],
                other_items: vec!["blob".into()],
            },
            EffectiveImport {
                name: "peckboard:plugin/log@1.0.0".into(),
                functions: vec![],
                other_items: vec![NOT_AN_INSTANCE.into()],
            },
            // WASI interfaces export types and resources: fine.
            EffectiveImport {
                name: "wasi:io/poll@0.2.6".into(),
                functions: vec!["poll".into()],
                other_items: vec!["pollable".into()],
            },
        ];
        let v = check_effective_imports(&imports, &requested, &BTreeSet::new());
        assert_eq!(v.len(), 2, "{v:?}");
        assert!(
            v.iter()
                .all(|x| matches!(x, ImportViolation::NotAFunction { .. }))
        );
    }

    #[test]
    fn hooks_only_capabilities_refuse_every_function_of_the_group() {
        let requested: BTreeSet<_> = [Capability::Store, Capability::Cards].into();
        let hooks_only: BTreeSet<_> = [Capability::Cards].into();
        let imports = vec![
            EffectiveImport {
                name: "peckboard:plugin/store@1.0.0".into(),
                functions: vec!["store-get".into()],
                ..Default::default()
            },
            EffectiveImport {
                name: "peckboard:plugin/cards@1.0.0".into(),
                functions: vec!["list-cards".into(), "create-card".into()],
                ..Default::default()
            },
        ];
        let v = check_effective_imports(&imports, &requested, &hooks_only);
        assert_eq!(v.len(), 2, "{v:?}");
        for violation in &v {
            assert!(matches!(
                violation,
                ImportViolation::HooksOnly {
                    capability: Capability::Cards,
                    ..
                }
            ));
            assert!(violation.to_string().contains("hooks_only"), "{violation}");
        }
        // Without the mark the same imports pass.
        assert!(check_effective_imports(&imports, &requested, &BTreeSet::new()).is_empty());
        assert_eq!(
            contract_functions(&imports),
            vec![Import::StoreGet, Import::ListCards, Import::CreateCard]
        );
    }
}
