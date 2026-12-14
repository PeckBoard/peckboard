//! Engines (one per memory budget) and the compiled-code cache.
//!
//! A cache file is `<cache_dir>/<sha256>-<engine id>.cwasm`: the magic
//! [`CACHE_MAGIC`], an HMAC-SHA256 over the file's name and the serialized
//! component, then the serialized component. The MAC key is generated once
//! per cache directory, kept in memory and in `<cache_dir>/.cache-mac-key`
//! (mode 0600). A file whose MAC does not verify (planted, truncated, from
//! another key) is ignored and the component recompiled: native code is
//! only ever loaded from a file this server wrote. Only components that
//! passed every load check are written ([`store_cache`]). The cache is
//! pruned by age and size when a host is built ([`prune_cache`]).

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};
use wasmtime::component::Component;
use wasmtime::{Config, Engine, OptLevel};

use crate::runtime;

/// Cache entries not used (loaded or written) for this long are removed
/// when a host is built.
pub const CACHE_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// When a host is built, the cache is trimmed (least recently used first)
/// to this many bytes.
pub const CACHE_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// The first bytes of a cache file.
pub const CACHE_MAGIC: &[u8; 8] = b"PBCWASM1";
const MAC_LEN: usize = 32;
/// The MAC key's file inside the cache directory.
const KEY_FILE: &str = ".cache-mac-key";
/// MAC keys in memory, per cache directory (read or generated once).
static KEYS: Mutex<Option<HashMap<PathBuf, [u8; MAC_LEN]>>> = Mutex::new(None);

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
/// (`<cache_dir>/<sha256>-<engine id>.cwasm`, used only when its MAC
/// verifies). With `keep` the component stays in memory for as long as the
/// returned lease lives (a load); without it (an install check) nothing is
/// added to the in-memory map. The third value is `true` when the component
/// was compiled now: the caller writes it to the disk cache with
/// [`store_cache`] once it passed every check.
pub(crate) fn compile(
    entry: &EngineEntry,
    sha256: &str,
    bytes: &[u8],
    cache_dir: Option<&Path>,
    keep: bool,
) -> Result<(Component, Option<CompiledLease>, bool), String> {
    let key = format!("{sha256}-{}", entry.id);
    if let Some((c, lease)) = lease_existing(&key, keep) {
        return Ok((c, lease, false));
    }
    let mut component = None;
    if let Some(dir) = cache_dir {
        component = read_cache(entry, dir, &key);
    }
    let fresh = component.is_none();
    let component = match component {
        Some(c) => c,
        None => {
            Component::from_binary(&entry.engine, bytes).map_err(|e| format!("compile: {e:#}"))?
        }
    };
    if !keep {
        return Ok((component, None, fresh));
    }
    let mut guard = COMPILED.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    if !map.contains_key(&key) && map.len() >= MAX_COMPILED {
        return Ok((component, None, fresh));
    }
    let e = map.entry(key.clone()).or_insert(Compiled {
        component,
        users: 0,
    });
    e.users += 1;
    Ok((e.component.clone(), Some(CompiledLease { key }), fresh))
}

/// The component cached under `key` in `dir`, when the file is trusted
/// ([`trusted_cache_file`]) and its MAC verifies; `None` otherwise (the
/// caller recompiles). A hit refreshes the file's modification time (the
/// age prune keeps what is used).
fn read_cache(entry: &EngineEntry, dir: &Path, key: &str) -> Option<Component> {
    let f = dir.join(format!("{key}.cwasm"));
    if std::fs::symlink_metadata(&f).is_err() {
        return None;
    }
    if let Err(why) = trusted_cache_file(&f) {
        tracing::warn!(file = %f.display(), "ignoring untrusted compiled cache: {why}");
        return None;
    }
    let mac_key = match cache_key(dir) {
        Ok(k) => k,
        Err(e) => {
            tracing::warn!(dir = %dir.display(), "compiled cache key unavailable: {e}");
            return None;
        }
    };
    let data = match std::fs::read(&f) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(file = %f.display(), "cannot read compiled cache: {e}");
            return None;
        }
    };
    let Some(serialized) = verified_payload(&mac_key, key, &data) else {
        tracing::warn!(
            file = %f.display(),
            "ignoring compiled cache whose MAC does not verify (not written by this server); recompiling"
        );
        return None;
    };
    // SAFETY: the bytes carry a valid HMAC-SHA256, under a key only this
    // server holds, over this file name (`<sha256>-<engine id>`) and the
    // bytes `Component::serialize` gave for the component with this SHA-256
    // compiled by this engine configuration, after it passed every load
    // check. Wasmtime additionally checks the header and the compatibility
    // hash. The bytes are in memory (not mapped), so a later change on disk
    // cannot affect loaded code.
    match unsafe { Component::deserialize(&entry.engine, serialized) } {
        Ok(c) => {
            let _ = std::fs::File::options()
                .write(true)
                .open(&f)
                .and_then(|h| h.set_modified(SystemTime::now()));
            Some(c)
        }
        Err(e) => {
            tracing::warn!(file = %f.display(), "ignoring unusable compiled cache: {e:#}");
            None
        }
    }
}

/// Write a component that passed every load check to the disk cache
/// (failures are logged: the cache is an optimisation).
pub(crate) fn store_cache(entry: &EngineEntry, sha256: &str, c: &Component, dir: &Path) {
    let key = format!("{sha256}-{}", entry.id);
    let file = dir.join(format!("{key}.cwasm"));
    let r = cache_dir_ready(dir)
        .map_err(|e| e.to_string())
        .and_then(|()| cache_key(dir))
        .and_then(|mac_key| write_cache(c, &file, &mac_key, &key).map_err(|e| e.to_string()));
    if let Err(e) = r {
        tracing::warn!(file = %file.display(), "cannot write compiled cache: {e}");
    }
}

/// HMAC-SHA256 (RFC 2104) of `name` and `payload` (length-prefixed name).
fn mac(key: &[u8; MAC_LEN], name: &str, payload: &[u8]) -> [u8; MAC_LEN] {
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for (i, b) in key.iter().enumerate() {
        ipad[i] ^= b;
        opad[i] ^= b;
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update((name.len() as u64).to_le_bytes());
    inner.update(name.as_bytes());
    inner.update(payload);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner);
    outer.finalize().into()
}

/// The serialized component inside a cache file's bytes, when the magic
/// and the MAC over `name` and it verify.
fn verified_payload<'a>(key: &[u8; MAC_LEN], name: &str, data: &'a [u8]) -> Option<&'a [u8]> {
    let head = CACHE_MAGIC.len() + MAC_LEN;
    if data.len() < head || &data[..CACHE_MAGIC.len()] != CACHE_MAGIC {
        return None;
    }
    let (tag, payload) = data[CACHE_MAGIC.len()..].split_at(MAC_LEN);
    let want = mac(key, name, payload);
    // Constant time: no early exit on the first differing byte.
    let diff = tag
        .iter()
        .zip(want.iter())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    (diff == 0).then_some(payload)
}

/// The MAC key of the cache in `dir`: from memory, else from
/// `<dir>/.cache-mac-key` when that is a trusted 32-byte file readable by
/// this user only, else a new random key written there (mode 0600). A
/// replaced key file is only read at the next start, and then every
/// existing entry fails its MAC and is recompiled.
fn cache_key(dir: &Path) -> Result<[u8; MAC_LEN], String> {
    let mut guard = KEYS.lock().unwrap_or_else(|e| e.into_inner());
    let keys = guard.get_or_insert_with(HashMap::new);
    let id = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if let Some(k) = keys.get(&id) {
        return Ok(*k);
    }
    let file = dir.join(KEY_FILE);
    let stored = trusted_key_file(&file)
        .ok()
        .and_then(|()| std::fs::read(&file).ok())
        .and_then(|b| <[u8; MAC_LEN]>::try_from(b.as_slice()).ok());
    let key = match stored {
        Some(k) => k,
        None => {
            let mut k = [0u8; MAC_LEN];
            getrandom::fill(&mut k).map_err(|e| format!("no randomness for the cache key: {e}"))?;
            cache_dir_ready(dir).map_err(|e| e.to_string())?;
            let mut tmp = tempfile::Builder::new()
                .prefix(".cache-mac-key-")
                .suffix(".tmp")
                .tempfile_in(dir)
                .map_err(|e| e.to_string())?;
            std::io::Write::write_all(&mut tmp, &k).map_err(|e| e.to_string())?;
            tmp.as_file().sync_all().map_err(|e| e.to_string())?;
            tmp.persist(&file).map_err(|e| e.error.to_string())?;
            k
        }
    };
    keys.insert(id, key);
    Ok(key)
}

/// The key file must be a regular file owned by this user that nobody else
/// may read or write.
fn trusted_key_file(f: &Path) -> Result<(), String> {
    trusted_cache_file(f)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let md = std::fs::symlink_metadata(f).map_err(|e| e.to_string())?;
        if md.mode() & 0o077 != 0 {
            return Err(format!("mode {:o} is not 0600", md.mode() & 0o777));
        }
    }
    Ok(())
}

/// Remove cache entries (and leftover temporary files) not used for
/// `max_age`, then the least recently used ones until the cache holds at
/// most `max_bytes`. Only regular `*.cwasm` and `.cwasm-*.tmp` files in
/// `dir` are touched. Returns how many files were removed.
pub fn prune_cache(dir: &Path, max_age: Duration, max_bytes: u64) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut kept: Vec<(PathBuf, SystemTime, u64)> = Vec::new();
    let mut removed = 0usize;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let entry = name.ends_with(".cwasm");
        let temp = name.starts_with(".cwasm-") && name.ends_with(".tmp");
        if !entry && !temp {
            continue;
        }
        let Ok(md) = std::fs::symlink_metadata(e.path()) else {
            continue;
        };
        if !md.file_type().is_file() {
            continue;
        }
        let mtime = md.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let age = now.duration_since(mtime).unwrap_or_default();
        // A temporary file older than an hour is an interrupted write.
        let stale = if temp {
            age > Duration::from_secs(3600)
        } else {
            age > max_age
        };
        if stale {
            if std::fs::remove_file(e.path()).is_ok() {
                removed += 1;
            }
        } else if entry {
            kept.push((e.path(), mtime, md.len()));
        }
    }
    let mut total: u64 = kept.iter().map(|k| k.2).sum();
    kept.sort_by_key(|k| k.1);
    for (path, _, len) in kept {
        if total <= max_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
            total = total.saturating_sub(len);
        }
    }
    if removed > 0 {
        tracing::info!(dir = %dir.display(), "pruned {removed} compiled cache file(s)");
    }
    removed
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

fn write_cache(
    c: &Component,
    file: &Path,
    mac_key: &[u8; MAC_LEN],
    name: &str,
) -> std::io::Result<()> {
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
    std::io::Write::write_all(&mut tmp, CACHE_MAGIC)?;
    std::io::Write::write_all(&mut tmp, &mac(mac_key, name, &bytes))?;
    std::io::Write::write_all(&mut tmp, &bytes)?;
    tmp.as_file().sync_all()?;
    match tmp.persist(file) {
        Ok(_) => Ok(()),
        // Another compile of the same component won the rename (Windows
        // refuses to replace a file that is being replaced or read): the
        // entry is keyed by content, so the file that is there is this one.
        // The temporary file is removed when the error is dropped.
        Err(_) if file.is_file() => Ok(()),
        Err(e) => Err(e.error),
    }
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

    /// Compile and write like a load that passed its checks.
    fn compile_and_store(entry: &EngineEntry, sha: &str, bytes: &[u8], cache: &Path) -> bool {
        let (c, _, fresh) = compile(entry, sha, bytes, Some(cache), false).unwrap();
        if fresh {
            store_cache(entry, sha, &c, cache);
        }
        fresh
    }

    #[test]
    fn cache_files_are_private_and_untrusted_ones_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let entry = engine_for(64 << 20).unwrap();
        let bytes = tiny();
        let sha = sha256_hex(&bytes);
        assert!(compile_and_store(&entry, &sha, &bytes, &cache));
        let file = cache.join(format!("{sha}-{}.cwasm", entry.id));
        assert!(file.is_file());
        trusted_cache_file(&file).unwrap();
        // The second compile is served from the verified file.
        assert!(!compile_and_store(&entry, &sha, &bytes, &cache));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&cache), 0o700);
            assert_eq!(mode(&file), 0o600);
            assert_eq!(mode(&cache.join(KEY_FILE)), 0o600);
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
            // A refused file is ignored and replaced after a fresh compile.
            assert!(compile_and_store(&entry, &sha, &bytes, &cache));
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

    /// A13 follow-up, Low 2: a cache file the server's own user wrote but
    /// this server did not (a planted serialized component, owner and mode
    /// right) fails its MAC and is recompiled, never deserialized.
    #[test]
    fn a_planted_cache_file_fails_its_mac_and_is_recompiled() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let entry = engine_for(64 << 20).unwrap();
        let bytes = wat::parse_str("(component (type (func (param \"planted\" u8))))").unwrap();
        let sha = sha256_hex(&bytes);
        let file = cache.join(format!("{sha}-{}.cwasm", entry.id));
        // A real serialized component (what an attacker can produce with
        // the same Wasmtime build), written with the old, unauthenticated
        // layout and the right owner and mode.
        let (c, _, _) = compile(&entry, &sha, &bytes, None, false).unwrap();
        cache_dir_ready(&cache).unwrap();
        std::fs::write(&file, c.serialize().unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        trusted_cache_file(&file).unwrap();
        assert!(read_cache(&entry, &cache, &format!("{sha}-{}", entry.id)).is_none());
        // With the magic but a MAC from another key: refused too.
        let other = mac(
            &[7u8; MAC_LEN],
            &format!("{sha}-{}", entry.id),
            &c.serialize().unwrap(),
        );
        let mut forged = CACHE_MAGIC.to_vec();
        forged.extend_from_slice(&other);
        forged.extend_from_slice(&c.serialize().unwrap());
        std::fs::write(&file, &forged).unwrap();
        assert!(read_cache(&entry, &cache, &format!("{sha}-{}", entry.id)).is_none());
        // A valid entry renamed to another component's name: refused.
        assert!(compile_and_store(&entry, &sha, &bytes, &cache));
        let renamed = format!("{}-{}", "0".repeat(64), entry.id);
        std::fs::copy(&file, cache.join(format!("{renamed}.cwasm"))).unwrap();
        assert!(read_cache(&entry, &cache, &renamed).is_none());
        // The compile path recompiles (fresh) instead of using the plant.
        std::fs::write(&file, &forged).unwrap();
        let (_, _, fresh) = compile(&entry, &sha, &bytes, Some(&cache), false).unwrap();
        assert!(fresh, "the planted file was used");
    }

    /// Low 6 / Low 2: a compile alone writes nothing (the caller stores a
    /// component only after its checks), and the prune removes old entries
    /// and trims the size.
    #[test]
    fn nothing_is_cached_before_the_checks_and_the_prune_trims() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let entry = engine_for(64 << 20).unwrap();
        let bytes = tiny();
        let sha = sha256_hex(&bytes);
        compile(&entry, &sha, &bytes, Some(&cache), false).unwrap();
        assert!(!cache.join(format!("{sha}-{}.cwasm", entry.id)).exists());

        std::fs::create_dir_all(&cache).unwrap();
        let old = SystemTime::now() - Duration::from_secs(40 * 24 * 3600);
        let mk = |name: &str, len: usize, at: SystemTime| {
            let p = cache.join(name);
            std::fs::write(&p, vec![0u8; len]).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(at)
                .unwrap();
            p
        };
        let stale = mk("a-x.cwasm", 10, old);
        let stale_tmp = mk(".cwasm-1.tmp", 10, old);
        let other = mk("notes.txt", 10, old);
        let older = mk(
            "b-x.cwasm",
            600,
            SystemTime::now() - Duration::from_secs(60),
        );
        let newer = mk("c-x.cwasm", 600, SystemTime::now());
        assert_eq!(prune_cache(&cache, CACHE_MAX_AGE, 1000), 3);
        assert!(!stale.exists() && !stale_tmp.exists() && !older.exists());
        assert!(newer.exists() && other.exists());
    }

    #[test]
    fn concurrent_compiles_use_distinct_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let entry = engine_for(64 << 20).unwrap();
        let bytes = tiny();
        let sha = sha256_hex(&bytes);
        let name = format!("{sha}-{}", entry.id);
        let key = [3u8; MAC_LEN];
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    let (c, _, _) = compile(&entry, &sha, &bytes, None, false).unwrap();
                    write_cache(&c, &cache.join(format!("{name}.cwasm")), &key, &name).unwrap();
                });
            }
        });
        let file = cache.join(format!("{name}.cwasm"));
        let b = std::fs::read(&file).unwrap();
        let payload = verified_payload(&key, &name, &b).expect("MAC verifies");
        // SAFETY: written by this test through `serialize`.
        unsafe { Component::deserialize(&entry.engine, payload) }.unwrap();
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
        let (_, none, _) = compile(&entry, &sha, &bytes, None, false).unwrap();
        assert!(none.is_none());
        assert_eq!(in_map(&key), None, "a check-only compile stayed in memory");
        let (_, a, _) = compile(&entry, &sha, &bytes, None, true).unwrap();
        let (_, b, _) = compile(&entry, &sha, &bytes, None, true).unwrap();
        assert_eq!(in_map(&key), Some(2));
        drop(a);
        assert_eq!(in_map(&key), Some(1));
        drop(b);
        assert_eq!(in_map(&key), None, "entry kept after the last unload");
    }

    /// A13 follow-up, Nit 2: `peck-plugin check` validates with
    /// `engine_features()`; it must accept and refuse exactly what this
    /// engine compiles. Each probe is compiled and validated; the two must
    /// agree.
    #[cfg(test)]
    mod feature_tests {
        use super::*;

        #[test]
        fn features_match_the_engine() {
            let entry = engine_for(64 << 20).unwrap();
            let features = peckboard_plugin_manifest::engine_features();
            let probes = [
                (
                    "plain",
                    "(component (core module (memory 1) (func (export \"f\"))))",
                ),
                (
                    "shared memory",
                    "(component (core module (memory 1 1 shared)))",
                ),
                (
                    "atomics",
                    "(component (core module (memory 1 1 shared) (func (drop (i32.atomic.load (i32.const 0))))))",
                ),
                (
                    "simd",
                    "(component (core module (func (result v128) (v128.const i64x2 0 0))))",
                ),
                ("exceptions", "(component (core module (tag)))"),
                ("externref", "(component (core module (table 1 externref)))"),
                (
                    "gc struct",
                    "(component (core module (type (struct (field i32)))))",
                ),
                (
                    "tail call",
                    "(component (core module (func $f (return_call $f))))",
                ),
                (
                    "multi memory",
                    "(component (core module (memory 1) (memory 1)))",
                ),
                ("memory64", "(component (core module (memory i64 1)))"),
            ];
            let mut refused = 0;
            for (name, wat) in probes {
                let bytes = wat::parse_str(wat).unwrap();
                let engine = Component::from_binary(&entry.engine, &bytes).is_ok();
                let check = wasmparser::Validator::new_with_features(features)
                    .validate_all(&bytes)
                    .is_ok();
                assert_eq!(
                    engine, check,
                    "{name}: engine accepts {engine}, check accepts {check}"
                );
                refused += usize::from(!engine);
            }
            assert!(refused >= 2, "the probes must include refused features");
        }
    }
}
