//! Engines (one per memory budget) and the compiled-code cache.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Mutex;

use sha2::{Digest, Sha256};
use wasmtime::component::Component;
use wasmtime::{Config, Engine, OptLevel};

use crate::runtime;

/// Native stack a guest may use.
const MAX_WASM_STACK: usize = 1024 * 1024;

#[derive(Clone)]
pub(crate) struct EngineEntry {
    pub engine: Engine,
    /// Short hex id of everything that makes compiled code compatible.
    pub id: String,
}

static ENGINES: Mutex<Option<HashMap<u64, EngineEntry>>> = Mutex::new(None);
static COMPILED: Mutex<Option<HashMap<String, Component>>> = Mutex::new(None);

struct ShaHasher(Sha256);

impl Hasher for ShaHasher {
    fn finish(&self) -> u64 {
        0
    }
    fn write(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn config(memory_budget: u64) -> Config {
    let mut c = Config::new();
    c.wasm_component_model(true);
    c.epoch_interruption(true);
    // Reserve exactly the budget: a memory never needs more address space.
    c.memory_reservation(memory_budget);
    c.max_wasm_stack(MAX_WASM_STACK);
    c.cranelift_opt_level(OptLevel::Speed);
    c.parallel_compilation(true);
    c
}

/// The engine for a memory budget (built once, registered with the epoch
/// ticker).
pub(crate) fn engine_for(memory_budget: u64) -> Result<EngineEntry, String> {
    let mut guard = ENGINES.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    if let Some(e) = map.get(&memory_budget) {
        return Ok(e.clone());
    }
    let engine = Engine::new(&config(memory_budget)).map_err(|e| format!("engine: {e:#}"))?;
    let mut h = ShaHasher(Sha256::new());
    engine.precompile_compatibility_hash().hash(&mut h);
    let id = hex(&h.0.finalize()[..8]);
    runtime::register_engine(&engine);
    let entry = EngineEntry { engine, id };
    map.insert(memory_budget, entry.clone());
    Ok(entry)
}

/// Compile a component, using the in-memory map and the on-disk cache
/// (`<cache_dir>/<sha256>-<engine id>.cwasm`).
pub(crate) fn compile(
    entry: &EngineEntry,
    sha256: &str,
    bytes: &[u8],
    cache_dir: Option<&Path>,
) -> Result<Component, String> {
    let key = format!("{sha256}-{}", entry.id);
    if let Some(c) = COMPILED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .get(&key)
    {
        return Ok(c.clone());
    }
    let file = cache_dir.map(|d| d.join(format!("{key}.cwasm")));
    let mut component = None;
    if let Some(f) = file.as_deref().filter(|f| f.is_file()) {
        // SAFETY: the cache directory belongs to the server (`<data>/plugins/
        // cache`); files there are written only by `serialize` below, under
        // a name that includes the component's SHA-256 and the engine's
        // compatibility hash. Wasmtime additionally checks the header. The
        // bytes are read into memory first (not mapped), so a cache file
        // changed on disk later cannot affect loaded code.
        let loaded = std::fs::read(f)
            .map_err(|e| wasmtime::format_err!("{e}"))
            .and_then(|b| unsafe { Component::deserialize(&entry.engine, b) });
        match loaded {
            Ok(c) => component = Some(c),
            Err(e) => {
                tracing::warn!(file = %f.display(), "ignoring unusable compiled cache: {e:#}")
            }
        }
    }
    let component = match component {
        Some(c) => c,
        None => {
            let c = Component::from_binary(&entry.engine, bytes)
                .map_err(|e| format!("compile: {e:#}"))?;
            if let Some(f) = &file
                && let Err(e) = write_cache(&c, f)
            {
                tracing::warn!(file = %f.display(), "cannot write compiled cache: {e}");
            }
            c
        }
    };
    COMPILED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(key, component.clone());
    Ok(component)
}

fn write_cache(c: &Component, file: &Path) -> std::io::Result<()> {
    let bytes = c
        .serialize()
        .map_err(|e| std::io::Error::other(format!("{e:#}")))?;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, file)
}

/// Forget in-memory compiled components (tests of the disk cache).
#[doc(hidden)]
pub fn clear_memory_cache() {
    if let Some(m) = COMPILED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        m.clear();
    }
}
