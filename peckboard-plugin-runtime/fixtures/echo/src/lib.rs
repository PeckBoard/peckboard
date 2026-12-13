//! Test guest for the plugin runtime. Hook `schedule.fire` passes its
//! payload to `models.list-models` (so the test host decides how long a
//! firing runs). Every other call arrives as hook `mcp.tool.invoke` with a
//! JSON payload whose `op` selects the behaviour:
//!
//! - `echo`: return the payload.
//! - `spin` `{ms}`: busy-loop for `ms` milliseconds (reads the clock).
//! - `loop`: loop forever without any import call.
//! - `call` `{iface, func, input}`: call any contract import; its result is
//!   the call's result.
//! - `alloc` `{bytes}`: allocate and touch `bytes` bytes.
//! - `thread`: return what `scope.caller-scope("thread")` returns (the test
//!   host answers with the OS thread it runs on).
//! - `spin-thread` `{ms}`: `spin`, then `thread`.
//! - `trap`: panic (traps; the instance is discarded).
//! - `counter`: per-instance call counter.
//! - `setups`: how many times `setup` ran in this instance.
//! - `exit`: `std::process::exit(3)`.
//! - `env`: number of environment variables.
//! - `fs`: try to list `/`.
//! - `print`: write a line to stdout and stderr.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

wit_bindgen::generate!({
    path: "../../../peckboard-plugin-sdk/wit",
    world: "plugin",
});

static COUNTER: AtomicU64 = AtomicU64::new(0);
static SETUPS: AtomicU64 = AtomicU64::new(0);

macro_rules! dispatch {
    ($iface:expr, $func:expr, $input:expr; $($m:ident :: $f:ident),* $(,)?) => {{
        let (iface, func, input): (&str, &str, &str) = ($iface, $func, $input);
        $(
            if iface == stringify!($m).replace('_', "-") && func == stringify!($f).replace('_', "-") {
                return peckboard::plugin::$m::$f(input);
            }
        )*
        Err(format!("fixture does not know {iface}#{func}"))
    }};
}

fn call_import(iface: &str, func: &str, input: &str) -> Result<String, String> {
    dispatch!(iface, func, input;
        store::store_put, store::store_get, store::store_list, store::store_delete,
        store::store_put_if_absent,
        settings::get_plugin_setting, settings::set_plugin_setting,
        http::http_request,
        exec::exec, exec::exec_any,
        files::list_project_files, files::read_file, files::read_file_base64, files::write_file,
        paths::read_path, paths::write_path, paths::list_path,
        ssh::ssh_probe, ssh::ssh_exec, ssh::ssh_read_file, ssh::ssh_write_file,
        ssh_keys::ssh_key_list,
        sessions_read::get_session, sessions_read::list_sessions,
        sessions_read::list_sessions_brief, sessions_read::session_events,
        sessions_read::read_session_events, sessions_read::list_all_sessions,
        sessions_write::create_session, sessions_write::session_meta_set,
        sessions_write::set_session_system_prompt, sessions_write::dispatch_capture,
        sessions_write::resume_session, sessions_write::deliver_message,
        sessions_control::interrupt_session, sessions_control::terminate_agent,
        sessions_control::clear_session, sessions_control::set_session_model,
        sessions_control::send_message,
        sessions_orchestrate::orchestrate_send, sessions_orchestrate::orchestrate_terminate,
        sessions_orchestrate::orchestrate_create_session,
        sessions_orchestrate::orchestrate_session_state,
        sessions_orchestrate::orchestrate_set_prompt,
        questions::ask_user, questions::get_answer, questions::session_questions,
        questions::answer_question,
        cards::list_cards, cards::create_card, cards::update_card,
        projects::list_projects, projects::list_folders,
        models::list_models,
        browser_runs::browser_runs, browser_runs::browser_run, browser_runs::browser_run_dom,
        browser_runs::browser_run_frame,
        scope::caller_scope,
        log::log,
    )
}

fn spin(ms: u64) {
    let start = Instant::now();
    let mut x = 0u64;
    while start.elapsed() < Duration::from_millis(ms) {
        x = std::hint::black_box(x.wrapping_add(1));
    }
}

fn field<'a>(v: &'a Value, key: &str) -> &'a Value {
    v.get(key).unwrap_or(&Value::Null)
}

struct Echo;

impl Guest for Echo {
    fn setup() -> Result<(), String> {
        SETUPS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn handle(hook: String, payload: String) -> Result<String, String> {
        if hook == "schedule.fire" {
            return peckboard::plugin::models::list_models(&payload);
        }
        let v: Value = serde_json::from_str(&payload).map_err(|e| e.to_string())?;
        let op = field(&v, "op").as_str().unwrap_or("echo");
        match op {
            "echo" => Ok(json!({ "hook": hook, "payload": v }).to_string()),
            "spin" => {
                spin(field(&v, "ms").as_u64().unwrap_or(0));
                Ok("spun".into())
            }
            "loop" => {
                let mut x = 0u64;
                loop {
                    x = std::hint::black_box(x.wrapping_add(1));
                }
            }
            "call" => call_import(
                field(&v, "iface").as_str().unwrap_or(""),
                field(&v, "func").as_str().unwrap_or(""),
                field(&v, "input").as_str().unwrap_or(""),
            ),
            "alloc" => {
                let n = field(&v, "bytes").as_u64().unwrap_or(0) as usize;
                let mut buf: Vec<u8> = Vec::new();
                buf.try_reserve_exact(n)
                    .map_err(|_| format!("allocation of {n} bytes failed"))?;
                buf.resize(n, 1);
                Ok(std::hint::black_box(buf).len().to_string())
            }
            "thread" => peckboard::plugin::scope::caller_scope("thread"),
            "spin-thread" => {
                spin(field(&v, "ms").as_u64().unwrap_or(0));
                peckboard::plugin::scope::caller_scope("thread")
            }
            "trap" => panic!("trap requested"),
            "counter" => Ok((COUNTER.fetch_add(1, Ordering::SeqCst) + 1).to_string()),
            "setups" => Ok(SETUPS.load(Ordering::SeqCst).to_string()),
            "exit" => std::process::exit(3),
            "env" => Ok(std::env::vars().count().to_string()),
            "fs" => match std::fs::read_dir("/") {
                Ok(d) => Ok(format!("listed {} entries", d.count())),
                Err(e) => Err(format!("fs: {e}")),
            },
            "print" => {
                println!("fixture stdout line");
                eprintln!("fixture stderr line");
                Ok("printed".into())
            }
            other => Err(format!("unknown op '{other}'")),
        }
    }

    fn shutdown() {}
}

export!(Echo);
