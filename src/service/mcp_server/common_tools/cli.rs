//! `run_command` — a general CLI executor gated by per-command **user
//! approval**.
//!
//! Unlike `git` / `run_tests` (which only ever invoke a fixed allowlist), this
//! tool can run any bare program — but only after a permission check:
//!
//! 1. If the program has a persisted **"always" approval** (recorded when a
//!    user answered *Approve always*, and manageable from Settings), it runs
//!    immediately via the unrestricted exec (`exec_any` semantics).
//! 2. Otherwise the caller emits an interactive prompt to the user (*Approve
//!    once / Approve always / Deny*) and returns `awaiting_approval` — the
//!    worker turn ends. When the user answers, the session resumes and the
//!    agent re-calls `run_command`; this time [`decide`] reads the user's real
//!    answer and runs the command, refuses it, or (for *always*) records a
//!    persisted grant keyed by program name.
//!
//! **Some callers skip the prompt entirely** (`auto_approve`): worker
//! sessions, and every session when the host-wide bypass escape hatch
//! (Settings → Agent Tool Permissions) is on. Their commands run
//! immediately. The scoping that makes the worker case acceptable lives in
//! `exec_impl` — cwd is pinned to the caller's own folder, the command is a
//! bare executable name, and args are an argv array (no shell) — so a worker
//! only ever runs programs against its own project folder. The bypass case is
//! a deliberate admin-set escape hatch: the gate is off host-wide.
//!
//! The pending request is correlated across the two calls by a key derived
//! from the caller's session + the exact command, so a re-call with the same
//! command finds its in-flight approval rather than prompting again.
//!
//! This module is host-native: all store / exec / answer operations call the
//! `crate::plugin::api` `*_impl` functions directly under the
//! [`super::host_bridge::NS`] namespace. It is intentionally synchronous so it
//! can run inside `spawn_blocking`; the async parts (emitting the question via
//! the broadcaster) live in the handler.

use serde_json::Value;

use super::host_bridge::{HostCtx, NS};
use crate::db::Db;
use crate::plugin::api::InvocationContext;
use crate::plugin::api::exec::exec_impl;
use crate::plugin::api::questions::get_answer_impl;
use crate::plugin::api::store::{store_delete_impl, store_get_impl, store_put_impl};

/// Document-store collections backing approvals (keyed under `NS`).
const ALWAYS_COLLECTION: &str = "cli_always"; // key = program name
const PENDING_COLLECTION: &str = "cli_pending"; // key = pending correlation key

const APPROVE_ONCE: &str = "Approve once";
const APPROVE_ALWAYS: &str = "Approve always";
const DENY: &str = "Deny";

/// Programs that need the user's approval on EVERY run: no "Approve
/// always", no worker auto-approval (only the admin's host-wide bypass
/// skips the prompt). `tailscale` can reconfigure the host's network and
/// tailnet identity through tailscaled's local API, which the agent sandbox
/// cannot fence off (a unix-socket connect isn't a filesystem access
/// Landlock checks).
pub const ALWAYS_ASK: &[&str] = &["tailscale", "tailscaled"];

/// The outcome of a single `decide` call, mapped to an MCP response by the
/// handler. `Ran` carries the (decorated) exec result; `NeedsPrompt` asks the
/// handler to emit the interactive question; `StillWaiting`/`Denied` are the
/// re-call outcomes.
pub enum Decision {
    Ran(Value),
    Denied(String),
    NeedsPrompt {
        token: String,
        display: String,
        options: Vec<String>,
    },
    StillWaiting(String),
}

/// Why a command may skip the interactive prompt. Absent (`None`) ⇒ ask the
/// user. The variant also names the `approved_via` field on the result, so a
/// transcript says which rule let the command through.
#[derive(Clone, Copy)]
pub enum AutoApprove {
    /// Worker session — exec is already pinned to its own project folder.
    Worker,
    /// Host-wide permission bypass (Settings → Agent Tool Permissions).
    Bypass,
}

impl AutoApprove {
    fn label(self) -> &'static str {
        match self {
            Self::Worker => "worker",
            Self::Bypass => "bypass",
        }
    }
}

/// The outcome of the approval half of the flow, before anything runs.
/// `Approved` carries the `approved_via` label for the result. Shared by
/// `run_command` ([`decide`]) and `run_background`, which runs the approved
/// command as a peckboard-managed background task instead.
pub enum Approval {
    Approved(&'static str),
    Denied(String),
    NeedsPrompt {
        token: String,
        display: String,
        options: Vec<String>,
    },
    StillWaiting(String),
}

/// The synchronous core of `run_command`, safe to run inside `spawn_blocking`.
/// Ports the plugin's two-step approval flow, minus the operator allowlist.
/// `auto_approve` (worker sessions, or the host-wide bypass setting) skips the
/// user prompt entirely: the command runs immediately under the same
/// folder-pinned exec.
pub fn decide(
    db: &Db,
    inv: &InvocationContext,
    session_id: &str,
    command: &str,
    argv: &[String],
    timeout: Option<u64>,
    auto_approve: Option<AutoApprove>,
) -> Result<Decision, String> {
    let key = pending_key(session_id, command, argv);
    Ok(
        match decide_approval(db, inv, &key, command, argv, auto_approve)? {
            Approval::Approved(via) => {
                Decision::Ran(run_now(db, inv, command, argv, timeout, via)?)
            }
            Approval::Denied(m) => Decision::Denied(m),
            Approval::StillWaiting(d) => Decision::StillWaiting(d),
            Approval::NeedsPrompt {
                token,
                display,
                options,
            } => Decision::NeedsPrompt {
                token,
                display,
                options,
            },
        },
    )
}

/// The approval gate alone: decides whether `command argv` may run for the
/// caller, without running it. `key` correlates the two-step prompt flow —
/// [`pending_key`] for `run_command`; a distinct key for another tool so its
/// pending prompts never consume each other's answers. Blocking (DB) — call
/// inside `spawn_blocking`.
pub fn decide_approval(
    db: &Db,
    inv: &InvocationContext,
    key: &str,
    command: &str,
    argv: &[String],
    auto_approve: Option<AutoApprove>,
) -> Result<Approval, String> {
    // Never a path to Peckboard's own DB, whoever approved it.
    refuse_own_db(db, command, argv)?;
    let ask_every_time = ALWAYS_ASK.contains(&command);
    // 0. Auto-approval — no prompt. A worker never auto-runs an
    // ask-every-time program; only the admin's host-wide bypass does.
    if let Some(via) = auto_approve
        && (!ask_every_time || matches!(via, AutoApprove::Bypass))
    {
        return Ok(Approval::Approved(via.label()));
    }
    // 1. Persisted "always" approval (never honoured for ask-every-time).
    if !ask_every_time && always_approved(db, command)? {
        return Ok(Approval::Approved("always"));
    }

    // 2. Interactive approval, correlated across the two-step flow.
    match pending_token(db, key)? {
        None => {
            // First call: park a pending request and ask the handler to prompt.
            let token = HostCtx::gen_id();
            store_put(
                db,
                PENDING_COLLECTION,
                key,
                serde_json::json!({ "token": token, "command": command, "args": argv }),
            )?;
            let options = if ask_every_time {
                vec![APPROVE_ONCE.into(), DENY.into()]
            } else {
                vec![APPROVE_ONCE.into(), APPROVE_ALWAYS.into(), DENY.into()]
            };
            Ok(Approval::NeedsPrompt {
                token,
                display: display(command, argv),
                options,
            })
        }
        Some(token) => {
            // Re-call: read the user's real answer. A status other than
            // "answered" ("pending", or "unknown" during the brief window
            // before the question event lands) means the user hasn't decided
            // yet — keep waiting, and never re-prompt (the pending record is
            // our proof we already asked).
            let ans = get_answer(db, inv, &token)?;
            let status = ans.get("status").and_then(|v| v.as_str()).unwrap_or("");
            if status != "answered" {
                return Ok(Approval::StillWaiting(display(command, argv)));
            }

            let rejected = ans
                .get("rejected")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let answer = ans.get("answer").and_then(|v| v.as_str()).unwrap_or("");
            // Consume the one-shot pending record now that it is decided.
            clear_pending(db, key)?;
            if rejected || answer == DENY {
                return Ok(Approval::Denied(format!(
                    "the user denied running `{}`",
                    display(command, argv)
                )));
            }
            if answer.starts_with(APPROVE_ALWAYS) && !ask_every_time {
                store_put(
                    db,
                    ALWAYS_COLLECTION,
                    command,
                    serde_json::json!({ "approved": true }),
                )?;
                Ok(Approval::Approved("approved_always"))
            } else if answer.starts_with(APPROVE_ONCE) || answer.starts_with(APPROVE_ALWAYS) {
                Ok(Approval::Approved("approved_once"))
            } else {
                Ok(Approval::Denied(format!(
                    "the user did not approve running `{}` (answer: {answer})",
                    display(command, argv)
                )))
            }
        }
    }
}

// ── helpers ───────────────────────────────────────────────────────────

fn run_now(
    db: &Db,
    inv: &InvocationContext,
    command: &str,
    argv: &[String],
    timeout: Option<u64>,
    approved_via: &str,
) -> Result<Value, String> {
    let mut req = serde_json::json!({ "command": command, "args": argv });
    if let Some(t) = timeout {
        req["timeout_secs"] = serde_json::json!(t);
    }
    // exec_any semantics: any bare executable, folder-pinned cwd.
    let out = exec_impl(db, &req.to_string(), inv, false, None);
    let mut result = parse_envelope(&out)?;
    if let Some(obj) = result.as_object_mut() {
        obj.insert(
            "command".to_string(),
            serde_json::json!(display(command, argv)),
        );
        obj.insert("approved_via".to_string(), serde_json::json!(approved_via));
    }
    Ok(result)
}

fn always_approved(db: &Db, program: &str) -> Result<bool, String> {
    let v = store_get(db, ALWAYS_COLLECTION, program)?;
    Ok(v["value"]["approved"].as_bool().unwrap_or(false))
}

fn pending_token(db: &Db, key: &str) -> Result<Option<String>, String> {
    let v = store_get(db, PENDING_COLLECTION, key)?;
    Ok(v["value"]["token"].as_str().map(str::to_string))
}

fn clear_pending(db: &Db, key: &str) -> Result<(), String> {
    let out = store_delete_impl(
        db,
        NS,
        &serde_json::json!({ "collection": PENDING_COLLECTION, "key": key }).to_string(),
        None,
    );
    parse_envelope(&out)?;
    Ok(())
}

fn store_put(db: &Db, collection: &str, key: &str, data: Value) -> Result<(), String> {
    let out = store_put_impl(
        db,
        NS,
        &serde_json::json!({ "collection": collection, "key": key, "data": data }).to_string(),
        None,
    );
    parse_envelope(&out)?;
    Ok(())
}

fn store_get(db: &Db, collection: &str, key: &str) -> Result<Value, String> {
    let out = store_get_impl(
        db,
        NS,
        &serde_json::json!({ "collection": collection, "key": key }).to_string(),
    );
    parse_envelope(&out)
}

fn get_answer(db: &Db, inv: &InvocationContext, token: &str) -> Result<Value, String> {
    let out = get_answer_impl(db, inv, &serde_json::json!({ "token": token }).to_string());
    parse_envelope(&out)
}

fn parse_envelope(out: &str) -> Result<Value, String> {
    let v: Value =
        serde_json::from_str(out).map_err(|e| format!("host returned invalid json: {e}"))?;
    if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
        return Err(err.to_string());
    }
    Ok(v)
}

/// Refuse a command that reaches for Peckboard's own SQLite DB (the data
/// dir's `peckboard.db` / `-wal` / `-shm`). Agents have "repaired" state by
/// writing rows directly (e.g. inserting `question-resolved`), which skips the
/// side effects the real tools run and leaves cards stuck. This is a string
/// match over the command line — a guard against the obvious path, not a
/// sandbox: an obfuscated reference (env-var indirection, globs) gets through.
pub fn refuse_own_db(db: &Db, command: &str, argv: &[String]) -> Result<(), String> {
    let home = std::env::var("HOME").ok();
    if references_own_db(db.data_dir(), home.as_deref(), command, argv) {
        return Err(
            "refused: this command references Peckboard's own database (peckboard.db). \
             Never read or write it directly — use the tools: reattach_worker (put a \
             detached worker back on its card), answer_question (resolve a pending \
             question and lift its card block), update_card (block/unblock, edit a card), \
             list_worker_sessions / read_worker_session (inspect state)."
                .to_string(),
        );
    }
    Ok(())
}

/// Pure core of [`refuse_own_db`]. A token counts when its file name is
/// `peckboard.db[-wal|-shm]` and its path (after `~` / `$HOME` expansion)
/// lies in `data_dir`, or looks like a default install
/// (`.peckboard/peckboard.db`). With no known data dir, any path to such a
/// file counts. A bare `peckboard.db` word is allowed: exec runs in the
/// project folder, and searching source for the name must keep working.
fn references_own_db(
    data_dir: Option<&std::path::Path>,
    home: Option<&str>,
    command: &str,
    argv: &[String],
) -> bool {
    let data_dir = data_dir.map(|d| d.to_string_lossy().trim_end_matches('/').to_string());
    std::iter::once(command)
        .chain(argv.iter().map(String::as_str))
        .flat_map(|s| {
            s.split(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '\'' | '"' | '`' | '(' | ')' | ';' | ',' | '=' | '<' | '>' | '|' | '&'
                    )
            })
        })
        .any(|token| {
            let name = token.rsplit('/').next().unwrap_or(token);
            if !matches!(
                name,
                "peckboard.db" | "peckboard.db-wal" | "peckboard.db-shm"
            ) || !token.contains('/')
            {
                return false;
            }
            let expanded = match home {
                Some(h) if token.starts_with("~/") => format!("{h}{}", &token[1..]),
                Some(h) if token.starts_with("$HOME/") => format!("{h}{}", &token[5..]),
                Some(h) if token.starts_with("${HOME}/") => format!("{h}{}", &token[7..]),
                _ => token.to_string(),
            };
            match &data_dir {
                Some(dir) => {
                    expanded.starts_with(&format!("{dir}/"))
                        || expanded.contains(".peckboard/peckboard.db")
                }
                None => true,
            }
        })
}

/// A human-readable rendering of the command for prompts and output.
pub fn display(command: &str, argv: &[String]) -> String {
    if argv.is_empty() {
        command.to_string()
    } else {
        format!("{command} {}", argv.join(" "))
    }
}

/// Correlation key for an in-flight approval: the caller's session + the exact
/// command, hashed so it stays within the store's key-length limit. Approvals
/// are remembered per program name; this key only matches a *re-call of the
/// same command in the same session* to its pending prompt.
pub fn pending_key(session_id: &str, command: &str, argv: &[String]) -> String {
    let mut h = Fnv::new();
    h.write(session_id.as_bytes());
    h.write(&[0]);
    h.write(command.as_bytes());
    for a in argv {
        h.write(&[0]);
        h.write(a.as_bytes());
    }
    format!("{command}.{:016x}", h.finish())
}

/// [`pending_key`] for `run_background`: same shape, but salted so a pending
/// `run_command` prompt for the identical command is never answered (and
/// consumed) by a `run_background` re-call, or vice versa.
pub fn background_pending_key(session_id: &str, command: &str, argv: &[String]) -> String {
    format!(
        "bg.{}",
        pending_key(&format!("{session_id}\0background"), command, argv)
    )
}
/// FNV-1a 64-bit — a tiny, dependency-free hash for the correlation key.
struct Fnv(u64);
impl Fnv {
    fn new() -> Self {
        Fnv(0xcbf29ce484222325)
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x100000001b3);
        }
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_key_is_stable_and_command_specific() {
        let a = pending_key("s1", "rg", &["foo".into()]);
        let b = pending_key("s1", "rg", &["foo".into()]);
        let c = pending_key("s1", "rg", &["bar".into()]);
        let d = pending_key("s2", "rg", &["foo".into()]);
        assert_eq!(a, b, "same inputs → same key");
        assert_ne!(a, c, "different args → different key");
        assert_ne!(a, d, "different session → different key");
        assert!(a.starts_with("rg."));
    }

    #[test]
    fn display_joins_argv() {
        assert_eq!(display("ls", &[]), "ls");
        assert_eq!(display("rg", &["-n".into(), "foo".into()]), "rg -n foo");
    }
    #[test]
    fn commands_touching_peckboards_own_db_are_refused() {
        let dir = std::path::Path::new("/home/u/.peckboard");
        let refused = |cmd: &str, args: &[&str]| {
            let argv: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            references_own_db(Some(dir), Some("/home/u"), cmd, &argv)
        };
        assert!(refused(
            "sqlite3",
            &["/home/u/.peckboard/peckboard.db", "select 1"]
        ));
        assert!(refused("sqlite3", &["~/.peckboard/peckboard.db-wal"]));
        assert!(refused(
            "python3",
            &[
                "-c",
                "import sqlite3; sqlite3.connect('$HOME/.peckboard/peckboard.db')"
            ]
        ));
        assert!(refused(
            "sh",
            &["-c", "cd x && sqlite3 /home/u/.peckboard/peckboard.db-shm"]
        ));
        // Searching the source for the name, or a scratch instance's DB, is fine.
        assert!(!refused("rg", &["peckboard.db", "src"]));
        assert!(!refused("sqlite3", &["/tmp/tmp.x/peckboard.db"]));
        assert!(!refused("cargo", &["test"]));
        // Unknown data dir (in-memory DB): any path to a peckboard.db counts.
        assert!(references_own_db(
            None,
            None,
            "sqlite3",
            &["/srv/pb/peckboard.db".to_string()]
        ));
    }

    #[test]
    fn tailscale_asks_every_time_even_for_workers() {
        let db = Db::in_memory().unwrap();
        let inv = InvocationContext::default();
        let ask = |cmd: &str, via| {
            let key = pending_key("s1", cmd, &[]);
            decide_approval(&db, &inv, &key, cmd, &[], via).unwrap()
        };
        // A worker auto-runs ordinary programs ...
        assert!(matches!(
            ask("rg", Some(AutoApprove::Worker)),
            Approval::Approved(_)
        ));
        // ... but tailscale prompts, and offers no "Approve always".
        match ask("tailscale", Some(AutoApprove::Worker)) {
            Approval::NeedsPrompt { options, .. } => {
                assert!(!options.iter().any(|o| o == APPROVE_ALWAYS), "{options:?}");
            }
            _ => panic!("tailscale must prompt"),
        }
        // The admin's host-wide bypass still skips the prompt.
        assert!(matches!(
            ask("tailscaled", Some(AutoApprove::Bypass)),
            Approval::Approved(_)
        ));
    }
}
