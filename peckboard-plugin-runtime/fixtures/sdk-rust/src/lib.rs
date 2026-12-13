//! Test guest built with the Rust plugin SDK. Hook `mcp.tool.invoke`; the
//! payload's `op` selects the behaviour:
//!
//! - `echo`: return the payload.
//! - `store` `{key, value}`: `store_put` then `store_get`; returns the reply.
//! - `http` `{url}`: `http_request`; returns the reply or the error.
//! - `verdict` `{cancel?}`: a cancel verdict with that reason, else skip.
//! - `loop`: never return.
//! - `spin` `{ms}`: busy-loop for `ms` milliseconds.
//! - `alloc` `{bytes}`: allocate and touch `bytes` bytes.
//! - `setups`: how many times `setup` ran in this instance.
//! - `random`: 16 bytes from `getrandom` (on `wasm32-wasip2` it reads the
//!   host's `wasi:random/random`), hex, and a `std` `RandomState` hash.

use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use peckboard_plugin_sdk::{Plugin, Verdict, export_plugin, host};
use serde_json::{Value, json};

static SETUPS: AtomicU64 = AtomicU64::new(0);

struct Fixture;

impl Plugin for Fixture {
    fn setup() -> Result<(), String> {
        SETUPS.fetch_add(1, Ordering::SeqCst);
        host::log_at("info", "sdk-rust fixture initialised");
        Ok(())
    }

    fn handle(hook: String, payload: String) -> Result<String, String> {
        let v: Value = serde_json::from_str(&payload).map_err(|e| e.to_string())?;
        match v["op"].as_str().unwrap_or("echo") {
            "echo" => Ok(json!({ "hook": hook, "payload": v }).to_string()),
            "store" => {
                host::store_put(&json!({ "key": v["key"], "value": v["value"] }))?;
                Ok(host::store_get(&json!({ "key": v["key"] }))?.to_string())
            }
            "http" => Ok(host::http_request(&json!({ "url": v["url"] }))?.to_string()),
            "verdict" => Ok(match v["cancel"].as_str() {
                Some(reason) => Verdict::cancel(reason),
                None => Verdict::skip(),
            }
            .to_json()),
            "loop" => {
                let mut x = 0u64;
                loop {
                    x = std::hint::black_box(x.wrapping_add(1));
                }
            }
            "spin" => {
                let end = Instant::now() + Duration::from_millis(v["ms"].as_u64().unwrap_or(0));
                while Instant::now() < end {
                    std::hint::spin_loop();
                }
                Ok("spun".into())
            }
            "alloc" => {
                let n = v["bytes"].as_u64().unwrap_or(0) as usize;
                let mut buf: Vec<u8> = Vec::new();
                buf.try_reserve_exact(n)
                    .map_err(|_| format!("allocation of {n} bytes failed"))?;
                buf.resize(n, 1);
                Ok(std::hint::black_box(buf).len().to_string())
            }
            "setups" => Ok(SETUPS.load(Ordering::SeqCst).to_string()),
            "random" => {
                let mut b = [0u8; 16];
                getrandom::fill(&mut b).map_err(|e| e.to_string())?;
                let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
                let hashed = std::collections::hash_map::RandomState::new().hash_one(0u8);
                Ok(json!({ "bytes": hex, "hash": hashed.to_string() }).to_string())
            }
            other => Err(format!("unknown op '{other}'")),
        }
    }
}

export_plugin!(Fixture);
