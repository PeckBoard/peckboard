//! The retired plugin permission strings and the capability each became.
//!
//! Plugins built for the old runtime asked for flat permission strings
//! (`data_store`, `session_control`, ...). The component runtime grants
//! capabilities instead (`peckboard_plugin_manifest::Capability`). This
//! table is the one place the two meet: it documents the mapping for the
//! porting guide and the legacy listing, and the four permission checks core
//! itself made are expressed through it:
//!
//! | Old check in core                                  | Capability now     |
//! | -------------------------------------------------- | ------------------ |
//! | `user_authority` (trusted caller of user requests)  | `user-authority`   |
//! | `session_control` (tools hidden from workers)       | `sessions-control` |
//! | `ssh_keys` (terminal resolver, vault keys)          | `ssh-keys`         |
//! | `ssh` (`terminal.*` hooks)                          | `ssh`              |

use peckboard_plugin_runtime::manifest::Capability;

/// Every old permission string and the capability that replaces it. `None`
/// where the permission became a manifest declaration (`mcp_tools`,
/// `ui.items`) or its host function was removed (`broadcast`,
/// `event_append`).
/// (Read by the legacy listing of A7 / A8; until then only by the tests.)
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const LEGACY_PERMISSIONS: &[(&str, Option<Capability>)] = &[
    ("ask_user", Some(Capability::Questions)),
    ("broadcast", None),
    ("browser_runs_read", Some(Capability::BrowserRuns)),
    ("cards_write", Some(Capability::Cards)),
    ("contribute_sidebar", None),
    ("data_store", Some(Capability::Store)),
    ("event_append", None),
    ("http_fetch", Some(Capability::Http)),
    ("http_request", Some(Capability::Http)),
    ("models_read", Some(Capability::Models)),
    ("process_exec", Some(Capability::Exec)),
    ("process_exec_any", Some(Capability::ExecAny)),
    ("project_files_read", Some(Capability::FilesRead)),
    ("project_files_write", Some(Capability::FilesWrite)),
    ("provide_mcp_tools", None),
    ("session_control", Some(Capability::SessionsControl)),
    ("session_dispatch", Some(Capability::SessionsWrite)),
    ("session_orchestrate", Some(Capability::SessionsOrchestrate)),
    ("session_prompt_write", Some(Capability::SessionsWrite)),
    ("session_read", Some(Capability::SessionsRead)),
    ("session_write", Some(Capability::SessionsWrite)),
    ("ssh", Some(Capability::Ssh)),
    ("ssh_keys", Some(Capability::SshKeys)),
    ("user_authority", Some(Capability::UserAuthority)),
    ("worker_questions", Some(Capability::Questions)),
];

#[cfg_attr(not(test), allow(dead_code))]
/// The capability an old permission string became, if any.
pub(crate) fn capability_for_permission(permission: &str) -> Option<Capability> {
    LEGACY_PERMISSIONS
        .iter()
        .find(|(p, _)| *p == permission)
        .and_then(|(_, c)| *c)
}

/// Capability that acts as the logged-in user on authed routes (old
/// `user_authority`).
pub(crate) const USER_AUTHORITY: Capability = Capability::UserAuthority;
/// A plugin holding this capability has every MCP tool hidden from worker
/// sessions (old `session_control` worker gate): its tools act on other
/// sessions folder-blind.
pub(crate) const WORKER_FORBIDDEN: Capability = Capability::SessionsControl;
/// Using vault keys for terminals (old `ssh_keys`).
pub(crate) const TERMINAL_KEYS: Capability = Capability::SshKeys;
/// Serving the `terminal.*` hooks (old `ssh`).
pub(crate) const TERMINAL_HOSTS: Capability = Capability::Ssh;

#[cfg(test)]
mod tests {
    use super::*;

    /// The old allowlist, as it stood before A5c (pinned so the table cannot
    /// silently lose an entry).
    const OLD_ALLOWED_PERMISSIONS: &[&str] = &[
        "cards_write",
        "ask_user",
        "broadcast",
        "browser_runs_read",
        "contribute_sidebar",
        "data_store",
        "event_append",
        "http_fetch",
        "process_exec",
        "http_request",
        "models_read",
        "process_exec_any",
        "project_files_read",
        "project_files_write",
        "provide_mcp_tools",
        "ssh",
        "ssh_keys",
        "session_dispatch",
        "session_control",
        "session_orchestrate",
        "session_read",
        "session_write",
        "session_prompt_write",
        "user_authority",
        "worker_questions",
    ];

    #[test]
    fn every_old_permission_is_mapped() {
        assert_eq!(LEGACY_PERMISSIONS.len(), OLD_ALLOWED_PERMISSIONS.len());
        for p in OLD_ALLOWED_PERMISSIONS {
            assert!(
                LEGACY_PERMISSIONS.iter().any(|(q, _)| q == p),
                "{p} is not in the table"
            );
        }
    }

    #[test]
    fn core_checks_map_to_their_capabilities() {
        assert_eq!(
            capability_for_permission("user_authority"),
            Some(USER_AUTHORITY)
        );
        assert_eq!(
            capability_for_permission("session_control"),
            Some(WORKER_FORBIDDEN)
        );
        assert_eq!(capability_for_permission("ssh_keys"), Some(TERMINAL_KEYS));
        assert_eq!(capability_for_permission("ssh"), Some(TERMINAL_HOSTS));
        assert_eq!(USER_AUTHORITY.as_str(), "user-authority");
        assert_eq!(WORKER_FORBIDDEN.as_str(), "sessions-control");
        assert_eq!(TERMINAL_KEYS.as_str(), "ssh-keys");
        assert_eq!(TERMINAL_HOSTS.as_str(), "ssh");
    }

    #[test]
    fn declarations_and_removed_functions_map_to_nothing() {
        for p in [
            "provide_mcp_tools",
            "contribute_sidebar",
            "broadcast",
            "event_append",
        ] {
            assert_eq!(capability_for_permission(p), None, "{p}");
        }
        assert_eq!(
            capability_for_permission("data_store"),
            Some(Capability::Store)
        );
        assert_eq!(
            capability_for_permission("process_exec_any"),
            Some(Capability::ExecAny)
        );
        assert_eq!(capability_for_permission("nope"), None);
    }
}
