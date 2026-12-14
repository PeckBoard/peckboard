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

/// Compiled components kept in memory, each with the number of loaded
/// plugins using it ([`CompiledLease`]). An entry goes when its last lease
/// is dropped (at unload), so the map holds only what loaded plugins use,
/// and never more than [`MAX_COMPILED`] entries.
static COMPILED: Mutex<Option<HashMap<String, Compiled>>> = Mutex::new(None);

/// Most compiled components the in-memory map holds. Beyond it a load
/// still works (its plugin keeps its own handle); it is just not shared.
pub(crate) const MAX_COMPILED: usize = 64;

struct Compiled {
    component: Component,
    users: usize,
}

/// A loaded plugin's use of an in-memory compiled component. Dropping it
/// (at unload) forgets the component once no other plugin uses it.
#[derive(Debug)]
pub(crate) struct CompiledLease {
    key: String,
}

impl Drop for CompiledLease {
    fn drop(&mut self) {
        let mut guard = COMPILED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(map) = guard.as_mut()
            && let Some(e) = map.get_mut(&self.key)
        {
            e.users = e.users.saturating_sub(1);
            if e.users == 0 {
                map.remove(&self.key);
            }
        }
    }
}

/// Compiled components in memory now (tests).
#[doc(hidden)]
pub fn compiled_in_memory() -> usize {
    COMPILED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map_or(0, HashMap::len)
}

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
/// (`<cache_dir>/<sha256>-<engine id>.cwasm`). With `keep` the component
/// stays in memory for as long as the returned lease lives (a load); without
/// it (an install check) nothing is added to the in-memory map.
pub(crate) fn compile(
    entry: &EngineEntry,
    sha256: &str,
    bytes: &[u8],
    cache_dir: Option<&Path>,
    keep: bool,
) -> Result<(Component, Option<CompiledLease>), String> {
    let key = format!("{sha256}-{}", entry.id);
    if let Some(found) = lease_existing(&key, keep) {
        return Ok(found);
    }
    let file = cache_dir.map(|d| d.join(format!("{key}.cwasm")));
    let mut component = None;
    if let Some(f) = file.as_deref()
        && f.exists()
    {
        match trusted_cache_file(f) {
            // SAFETY: the file is a regular file owned by this process's
            // user, writable by nobody else, in the server's cache
            // directory, under the name `serialize` below gives the
            // component with this SHA-256 compiled by this engine
            // configuration. Path grants and program write roots never
            // reach Peckboard's data directory (guard and exec profile), so
            // no plugin can plant it. Wasmtime additionally checks the
            // header and the compatibility hash. The bytes are read into
            // memory first (not mapped), so a later change on disk cannot
            // affect loaded code.
            Ok(()) => {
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
            Err(why) => {
                tracing::warn!(file = %f.display(), "ignoring untrusted compiled cache: {why}")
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
    if !keep {
        return Ok((component, None));
    }
    let mut guard = COMPILED.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    if !map.contains_key(&key) && map.len() >= MAX_COMPILED {
        return Ok((component, None));
    }
    let e = map.entry(key.clone()).or_insert(Compiled {
        component,
        users: 0,
    });
    e.users += 1;
    Ok((e.component.clone(), Some(CompiledLease { key })))
}

fn lease_existing(key: &str, keep: bool) -> Option<(Component, Option<CompiledLease>)> {
    let mut guard = COMPILED.lock().unwrap_or_else(|e| e.into_inner());
    let e = guard.get_or_insert_with(HashMap::new).get_mut(key)?;
    if !keep {
        return Some((e.component.clone(), None));
    }
    e.users += 1;
    Some((
        e.component.clone(),
        Some(CompiledLease {
            key: key.to_string(),
        }),
    ))
}

/// A cache file is used only when it is a regular file (not a symlink)
/// owned by this process's user with no group or other write bit.
fn trusted_cache_file(f: &Path) -> Result<(), String> {
    let md = std::fs::symlink_metadata(f).map_err(|e| e.to_string())?;
    if !md.file_type().is_file() {
        return Err("not a regular file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        if md.uid() != me {
            return Err(format!("owned by uid {}, not {me}", md.uid()));
        }
        if md.mode() & 0o022 != 0 {
            return Err(format!(
                "mode {:o} is group or other writable",
                md.mode() & 0o777
            ));
        }
    }
    Ok(())
}

/// Create the cache directory with mode 0700 (and tighten an existing one
/// this user owns).
fn cache_dir_ready(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let md = std::fs::symlink_metadata(dir)?;
        if !md.file_type().is_dir() {
            return Err(std::io::Error::other("cache path is not a directory"));
        }
        // SAFETY: geteuid has no preconditions and cannot fail.
        if md.uid() != unsafe { libc::geteuid() } {
            return Err(std::io::Error::other(
                "cache directory is owned by another user",
            ));
        }
        if md.mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

fn write_cache(c: &Component, file: &Path) -> std::io::Result<()> {
    let bytes = c
        .serialize()
        .map_err(|e| std::io::Error::other(format!("{e:#}")))?;
    let dir = file
        .parent()
        .ok_or_else(|| std::io::Error::other("cache file has no directory"))?;
    cache_dir_ready(dir)?;
    // A fresh, uniquely named temporary file (mode 0600 on Unix) per
    // write, renamed over the target: two compiles of the same component
    // never share a temporary file, and a reader sees either no file or a
    // complete one.
    let mut tmp = tempfile::Builder::new()
        .prefix(".cwasm-")
        .suffix(".tmp")
        .tempfile_in(dir)?;
    std::io::Write::write_all(&mut tmp, &bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(file).map_err(|e| e.error)?;
    Ok(())
}

/// Forget in-memory compiled components (tests of the disk cache).
#[doc(hidden)]
pub fn clear_memory_cache() {
    if let Some(m) = COMPILED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        m.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny() -> Vec<u8> {
        wat::parse_str("(component)").unwrap()
    }

    #[test]
    fn cache_files_are_private_and_untrusted_ones_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let entry = engine_for(64 << 20).unwrap();
        let bytes = tiny();
        let sha = sha256_hex(&bytes);
        compile(&entry, &sha, &bytes, Some(&cache), false).unwrap();
        let file = cache.join(format!("{sha}-{}.cwasm", entry.id));
        assert!(file.is_file());
        trusted_cache_file(&file).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&cache), 0o700);
            assert_eq!(mode(&file), 0o600);
            // Group-writable: refused.
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o620)).unwrap();
            assert!(trusted_cache_file(&file).unwrap_err().contains("writable"));
            // A symlink to a planted file: refused.
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
            let planted = dir.path().join("planted.cwasm");
            std::fs::copy(&file, &planted).unwrap();
            std::fs::remove_file(&file).unwrap();
            std::os::unix::fs::symlink(&planted, &file).unwrap();
            assert!(trusted_cache_file(&file).unwrap_err().contains("regular"));
            // A refused file is ignored and replaced by a fresh compile.
            compile(&entry, &sha, &bytes, Some(&cache), false).unwrap();
            let md = std::fs::symlink_metadata(&file).unwrap();
            assert!(md.file_type().is_file());
        }
        // No temporary file is left behind.
        let leftovers: Vec<_> = std::fs::read_dir(&cache)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn concurrent_compiles_use_distinct_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let entry = engine_for(64 << 20).unwrap();
        let bytes = tiny();
        let sha = sha256_hex(&bytes);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    let (c, _) = compile(&entry, &sha, &bytes, None, false).unwrap();
                    write_cache(&c, &cache.join(format!("{sha}-{}.cwasm", entry.id))).unwrap();
                });
            }
        });
        let file = cache.join(format!("{sha}-{}.cwasm", entry.id));
        let b = std::fs::read(&file).unwrap();
        // SAFETY: written by this test through `serialize`.
        unsafe { Component::deserialize(&entry.engine, b) }.unwrap();
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 1);
    }

    fn in_map(key: &str) -> Option<usize> {
        COMPILED
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|m| m.get(key).map(|e| e.users))
    }

    #[test]
    fn check_compiles_stay_out_and_leases_drop_entries() {
        let entry = engine_for(64 << 20).unwrap();
        // Unique to this test: no other test leases it.
        let bytes =
            wat::parse_str("(component (type (func)) (type (func (param \"x\" u32))))").unwrap();
        let sha = sha256_hex(&bytes);
        let key = format!("{sha}-{}", entry.id);
        let (_, none) = compile(&entry, &sha, &bytes, None, false).unwrap();
        assert!(none.is_none());
        assert_eq!(in_map(&key), None, "a check-only compile stayed in memory");
        let (_, a) = compile(&entry, &sha, &bytes, None, true).unwrap();
        let (_, b) = compile(&entry, &sha, &bytes, None, true).unwrap();
        assert_eq!(in_map(&key), Some(2));
        drop(a);
        assert_eq!(in_map(&key), Some(1));
        drop(b);
        assert_eq!(in_map(&key), None, "entry kept after the last unload");
    }
}
