//! Host functions, one per contract import, named after today's
//! `peckboard_*` host functions without the prefix.
//!
//! Each JSON helper (`host::store_put(&input)`) serializes `input`, calls
//! the import, parses the reply and returns it; any error — a capability
//! denial (`"denied: …"`), a failed operation, or an `{"error": …}` reply —
//! becomes `Err(String)`. [`raw`] has the same functions on plain strings.
//!
//! Only the imports a plugin calls become imports of its component.

use serde::Serialize;
use serde_json::Value;

/// Invokes `$m!` with `(rust_name, wit_interface_module, "interface", "function")`
/// for every contract import, in contract order.
macro_rules! for_each_host_fn {
    ($m:ident) => {
        $m! {
            (store_put, store, "store", "store-put"),
            (store_get, store, "store", "store-get"),
            (store_list, store, "store", "store-list"),
            (store_delete, store, "store", "store-delete"),
            (store_put_if_absent, store, "store", "store-put-if-absent"),
            (get_plugin_setting, settings, "settings", "get-plugin-setting"),
            (set_plugin_setting, settings, "settings", "set-plugin-setting"),
            (http_request, http, "http", "http-request"),
            (exec, exec, "exec", "exec"),
            (exec_any, exec, "exec", "exec-any"),
            (list_project_files, files, "files", "list-project-files"),
            (read_file, files, "files", "read-file"),
            (read_file_base64, files, "files", "read-file-base64"),
            (write_file, files, "files", "write-file"),
            (read_path, paths, "paths", "read-path"),
            (write_path, paths, "paths", "write-path"),
            (list_path, paths, "paths", "list-path"),
            (ssh_probe, ssh, "ssh", "ssh-probe"),
            (ssh_exec, ssh, "ssh", "ssh-exec"),
            (ssh_read_file, ssh, "ssh", "ssh-read-file"),
            (ssh_write_file, ssh, "ssh", "ssh-write-file"),
            (ssh_key_list, ssh_keys, "ssh-keys", "ssh-key-list"),
            (get_session, sessions_read, "sessions-read", "get-session"),
            (list_sessions, sessions_read, "sessions-read", "list-sessions"),
            (list_sessions_brief, sessions_read, "sessions-read", "list-sessions-brief"),
            (session_events, sessions_read, "sessions-read", "session-events"),
            (read_session_events, sessions_read, "sessions-read", "read-session-events"),
            (list_all_sessions, sessions_read, "sessions-read", "list-all-sessions"),
            (create_session, sessions_write, "sessions-write", "create-session"),
            (session_meta_set, sessions_write, "sessions-write", "session-meta-set"),
            (set_session_system_prompt, sessions_write, "sessions-write", "set-session-system-prompt"),
            (dispatch_capture, sessions_write, "sessions-write", "dispatch-capture"),
            (resume_session, sessions_write, "sessions-write", "resume-session"),
            (deliver_message, sessions_write, "sessions-write", "deliver-message"),
            (interrupt_session, sessions_control, "sessions-control", "interrupt-session"),
            (terminate_agent, sessions_control, "sessions-control", "terminate-agent"),
            (clear_session, sessions_control, "sessions-control", "clear-session"),
            (set_session_model, sessions_control, "sessions-control", "set-session-model"),
            (send_message, sessions_control, "sessions-control", "send-message"),
            (orchestrate_send, sessions_orchestrate, "sessions-orchestrate", "orchestrate-send"),
            (orchestrate_terminate, sessions_orchestrate, "sessions-orchestrate", "orchestrate-terminate"),
            (orchestrate_create_session, sessions_orchestrate, "sessions-orchestrate", "orchestrate-create-session"),
            (orchestrate_session_state, sessions_orchestrate, "sessions-orchestrate", "orchestrate-session-state"),
            (orchestrate_set_prompt, sessions_orchestrate, "sessions-orchestrate", "orchestrate-set-prompt"),
            (ask_user, questions, "questions", "ask-user"),
            (get_answer, questions, "questions", "get-answer"),
            (session_questions, questions, "questions", "session-questions"),
            (answer_question, questions, "questions", "answer-question"),
            (list_cards, cards, "cards", "list-cards"),
            (create_card, cards, "cards", "create-card"),
            (update_card, cards, "cards", "update-card"),
            (list_projects, projects, "projects", "list-projects"),
            (list_folders, projects, "projects", "list-folders"),
            (list_models, models, "models", "list-models"),
            (browser_runs, browser_runs, "browser-runs", "browser-runs"),
            (browser_run, browser_runs, "browser-runs", "browser-run"),
            (browser_run_dom, browser_runs, "browser-runs", "browser-run-dom"),
            (browser_run_frame, browser_runs, "browser-runs", "browser-run-frame"),
            (caller_scope, scope, "scope", "caller-scope"),
            (granted_network, scope, "scope", "granted-network"),
            (log, log, "log", "log"),
        }
    };
}

macro_rules! define_raw {
    ($(($name:ident, $module:ident, $iface:literal, $func:literal),)*) => {
        /// The host functions on plain strings: `input` is passed through
        /// and the reply returned unparsed.
        pub mod raw {
            $(
                #[doc = concat!("`", $iface, "#", $func, "`.")]
                pub fn $name(input: &str) -> Result<String, String> {
                    #[cfg(target_arch = "wasm32")]
                    {
                        crate::bindings::peckboard::plugin::$module::$name(input)
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        super::mock::dispatch(stringify!($name), input)
                    }
                }
            )*
        }

        /// Every host function as `(name, interface, function)`, in contract
        /// order. `name` is today's host-function name without `peckboard_`.
        pub const HOST_FUNCTIONS: &[(&str, &str, &str)] = &[
            $((stringify!($name), $iface, $func),)*
        ];

        $(
            #[doc = concat!("`", $iface, "#", $func, "` with a JSON input and reply.")]
            pub fn $name<T: Serialize + ?Sized>(input: &T) -> Result<Value, String> {
                let input = serde_json::to_string(input).map_err(|e| e.to_string())?;
                parse_reply(&raw::$name(&input)?)
            }
        )*
    };
}

for_each_host_fn!(define_raw);

/// Parse a host reply. An object with a non-null `error` field (the shape
/// 0.x host functions used for failures) becomes `Err`.
pub fn parse_reply(out: &str) -> Result<Value, String> {
    if out.is_empty() {
        return Ok(Value::Null);
    }
    let v: Value =
        serde_json::from_str(out).map_err(|e| format!("host returned invalid JSON: {e}"))?;
    match v.get("error") {
        Some(Value::Null) | None => Ok(v),
        Some(Value::String(s)) => Err(s.clone()),
        Some(other) => Err(other.to_string()),
    }
}

/// Write to the Peckboard log at `level` (`debug`, `info`, `warn`, `error`).
/// Logging never fails the caller.
pub fn log_at(level: &str, message: &str) {
    let _ = raw::log(&serde_json::json!({ "level": level, "message": message }).to_string());
}

/// Who the current call acts for (`caller_scope` reply).
pub fn scope() -> Result<Value, String> {
    caller_scope(&serde_json::json!({}))
}

/// This plugin's own effective network grant (`granted_network` reply):
/// `{hosts, origins, loopback, lan, exec_network, network_programs,
/// all_programs_network}`. Needs no capability. Use it to bind a program
/// with network access (for example `curl`) to the granted origins.
pub fn network_grant() -> Result<Value, String> {
    granted_network(&serde_json::json!({}))
}

/// Host calls on native targets, for plugin unit tests: a per-thread
/// handler receives `(name, input)` (name as in [`HOST_FUNCTIONS`]) and
/// returns the raw reply.
#[cfg(not(target_arch = "wasm32"))]
pub mod mock {
    use std::cell::RefCell;

    type Handler = Box<dyn FnMut(&str, &str) -> Result<String, String>>;

    thread_local! {
        static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
    }

    /// Install the handler for this thread (replacing any previous one).
    pub fn set(handler: impl FnMut(&str, &str) -> Result<String, String> + 'static) {
        HANDLER.with(|h| *h.borrow_mut() = Some(Box::new(handler)));
    }

    /// Remove this thread's handler.
    pub fn clear() {
        HANDLER.with(|h| *h.borrow_mut() = None);
    }

    pub(crate) fn dispatch(name: &str, input: &str) -> Result<String, String> {
        HANDLER.with(|h| match h.borrow_mut().as_mut() {
            Some(f) => f(name, input),
            None => Err(format!(
                "host function '{name}' called on a native target without a handler \
                 (use peckboard_plugin_sdk::host::mock::set)"
            )),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peckboard_plugin_manifest::Import;

    #[test]
    fn table_matches_the_contract() {
        let contract: Vec<(&str, &str, &str)> = Import::ALL
            .iter()
            .map(|i| (i.legacy_name(), i.interface(), i.function()))
            .collect();
        assert_eq!(HOST_FUNCTIONS, contract.as_slice());
    }

    #[test]
    fn json_helpers_use_the_mock_and_map_errors() {
        mock::set(|name, input| match name {
            "store_put" => Ok(format!("{{\"saw\":{input}}}")),
            "store_get" => Ok(r#"{"error":"no such key"}"#.into()),
            other => Err(format!("denied: {other}")),
        });
        let v = store_put(&serde_json::json!({"key": "k"})).unwrap();
        assert_eq!(v["saw"]["key"], "k");
        assert_eq!(
            store_get(&serde_json::json!({"key": "k"})).unwrap_err(),
            "no such key"
        );
        assert_eq!(
            list_cards(&serde_json::json!({})).unwrap_err(),
            "denied: list_cards"
        );
        mock::clear();
        assert!(raw::log("{}").unwrap_err().contains("without a handler"));
    }

    #[test]
    fn network_grant_calls_granted_network() {
        mock::set(|name, input| match name {
            "granted_network" => {
                assert_eq!(input, "{}");
                Ok(r#"{"hosts":[],"origins":["http://10.0.0.5:80"]}"#.into())
            }
            other => Err(format!("unexpected {other}")),
        });
        let g = network_grant().unwrap();
        assert_eq!(g["origins"][0], "http://10.0.0.5:80");
        mock::clear();
    }

    #[test]
    fn replies() {
        assert_eq!(parse_reply("").unwrap(), Value::Null);
        assert_eq!(parse_reply(r#"{"error":null,"a":1}"#).unwrap()["a"], 1);
        assert!(parse_reply("nope").unwrap_err().contains("invalid JSON"));
    }
}
