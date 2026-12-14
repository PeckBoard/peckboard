//! The selectable model catalog (`list_models`).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use super::error_json;
use crate::db::Db;
use crate::provider::availability::{AvailabilitySettings, AvailabilitySnapshot};
use crate::provider::registry::{ProviderInfo, ProviderRegistry};

/// How long a discovered catalog is served without starting a refresh.
const CATALOG_FRESH: Duration = Duration::from_secs(15);

/// How long a listing waits for the very first discovery before it answers
/// with an empty list (discovery goes on in the background). Kept far below
/// the shortest timeout a plugin page puts on its first request
/// (Storyboards: 2 s).
const FIRST_BUILD_WAIT: Duration = Duration::from_millis(500);

/// The part of a model listing that needs provider discovery (CLI probes,
/// HTTP catalogs, auth checks): seconds per provider on a real install.
struct Discovered {
    /// `AvailabilitySnapshot::models` / `auth` / `capabilities`.
    models: Vec<String>,
    auth: HashMap<String, Option<bool>>,
    capabilities: HashMap<String, crate::provider::availability::ModelRequirements>,
    /// The dynamic∪static catalog the listing is rendered from.
    providers: Vec<ProviderInfo>,
}

struct Entry {
    /// The registry the entry came from. A weak reference keeps the
    /// allocation (and so the address used as the key) from being reused
    /// while the entry exists.
    registry: Weak<ProviderRegistry>,
    at: Instant,
    found: Arc<Discovered>,
}

#[derive(Default)]
struct Catalogs {
    entries: HashMap<usize, Entry>,
    /// Registries with a discovery thread running (first build or refresh).
    building: HashSet<usize>,
}

fn catalogs() -> std::sync::MutexGuard<'static, Catalogs> {
    static CATALOGS: OnceLock<Mutex<Catalogs>> = OnceLock::new();
    CATALOGS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Clears the "discovery running" mark when the thread ends, however it ends.
struct Building(usize);
impl Drop for Building {
    fn drop(&mut self) {
        catalogs().building.remove(&self.0);
    }
}

async fn discover(registry: &Arc<ProviderRegistry>, db: &Db) -> Result<Discovered, String> {
    let snapshot = registry
        .availability_snapshot(db)
        .await
        .map_err(|e| e.to_string())?;
    let providers = registry
        .list_providers_with_models_union_except(&snapshot.hidden_providers)
        .await;
    Ok(Discovered {
        models: snapshot.models,
        auth: snapshot.auth,
        capabilities: snapshot.capabilities,
        providers,
    })
}

/// Start one discovery for `registry` on its own thread, unless one runs.
fn start_discovery(registry: &Arc<ProviderRegistry>, db: &Db) {
    let key = Arc::as_ptr(registry) as usize;
    if !catalogs().building.insert(key) {
        return;
    }
    let (registry, db) = (registry.clone(), db.clone());
    let spawned = std::thread::Builder::new()
        .name("plugin-model-catalog".into())
        .spawn(move || {
            let _building = Building(key);
            let found = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("runtime: {e}"))
                .and_then(|rt| rt.block_on(discover(&registry, &db)));
            match found {
                Ok(found) => {
                    catalogs().entries.insert(
                        key,
                        Entry {
                            registry: Arc::downgrade(&registry),
                            at: Instant::now(),
                            found: Arc::new(found),
                        },
                    );
                }
                Err(e) => tracing::warn!("plugin model catalog: discovery failed: {e}"),
            }
        });
    if spawned.is_err() {
        catalogs().building.remove(&key);
    }
}

/// The discovered catalog for `registry`, without ever waiting on discovery
/// beyond [`FIRST_BUILD_WAIT`].
///
/// A plugin page asks for the model list every time it opens and on every
/// poll, and drops an answer that takes longer than its own timeout. So a
/// listing never runs discovery itself: it reads the last discovered
/// catalog, starts a background refresh when that is older than
/// [`CATALOG_FRESH`], and only when there is none yet waits a moment for the
/// first one (`None` after that: the caller answers with an empty list and
/// the real one is there on a later call).
fn discovered(registry: &Arc<ProviderRegistry>, db: &Db) -> Option<Arc<Discovered>> {
    let key = Arc::as_ptr(registry) as usize;
    let cached = {
        let mut c = catalogs();
        c.entries.retain(|_, e| e.registry.strong_count() > 0);
        c.entries
            .get(&key)
            .map(|e| (e.found.clone(), e.at.elapsed() > CATALOG_FRESH))
    };
    if let Some((found, stale)) = cached {
        if stale {
            start_discovery(registry, db);
        }
        return Some(found);
    }
    start_discovery(registry, db);
    let waited = Instant::now();
    loop {
        {
            let c = catalogs();
            if let Some(e) = c.entries.get(&key) {
                return Some(e.found.clone());
            }
            if !c.building.contains(&key) {
                return None;
            }
        }
        if waited.elapsed() >= FIRST_BUILD_WAIT {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Discover the catalog in the background, at boot, so the first plugin page
/// that lists models finds it ready. Waits `after` first: providers register
/// during boot.
pub(crate) fn warm_model_catalog(db: Db, registry: Arc<ProviderRegistry>, after: Duration) {
    let _ = std::thread::Builder::new()
        .name("plugin-model-warm".into())
        .spawn(move || {
            std::thread::sleep(after);
            start_discovery(&registry, &db);
        });
}

/// `peckboard_list_models` — the model catalog a plugin may offer for
/// session creation, across every non-hidden provider. THINKING MODELS ONLY,
/// filtered server-side: a non-thinking model must not be selectable at all,
/// so the filter is not left to callers. Reads the same registry that backs
/// `GET /api/models`, but through the dynamic∪static union
/// (`list_providers_with_models_union_except`) so a registry-known model a
/// stale external catalog hides — `claude-fable-5` behind an older `claude`
/// CLI — stays listed. Metadata only: id, display name, provider, account
/// id, tier. Never credentials, tokens, or account material.
///
/// Provider discovery is NOT run by this call (see [`discovered`]): a new
/// account or model shows up after the next background refresh. What the
/// operator sets (hidden providers and models, disabled providers and
/// accounts) and usage-limit holds are read fresh on every call.
pub(crate) fn list_models_impl(db: &Db, registry: Option<Arc<ProviderRegistry>>) -> String {
    let Some(registry) = registry else {
        return error_json("provider registry unavailable");
    };
    let db = db.clone();
    // Host functions run synchronously inside a plugin call (often on a tokio
    // worker); the settings reads are async. Same isolation as
    // `perform_outbound_http`: a dedicated thread with its own runtime.
    let result = std::thread::spawn(move || -> Result<serde_json::Value, String> {
        let Some(found) = discovered(&registry, &db) else {
            return Ok(serde_json::json!({ "models": [] }));
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("runtime: {e}"))?;
        let (settings, hidden_providers) = rt.block_on(async {
            let settings = AvailabilitySettings::load(&db)
                .await
                .map_err(|e| e.to_string())?;
            let hidden = crate::routes::settings::load_hidden_providers(db.clone())
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>((settings, hidden))
        })?;
        let availability = AvailabilitySnapshot {
            settings,
            hidden_providers,
            models: found.models.clone(),
            auth: found.auth.clone(),
            capabilities: found.capabilities.clone(),
        };
        let mut models = Vec::new();
        for p in &found.providers {
            for m in &p.models {
                let id = format!("{}:{}", p.id, m.id);
                if !m.is_thinking() || availability.check(&registry, &id).is_err() {
                    continue;
                }
                let (_, account_id) = crate::provider::registry::split_model_account(&m.id);
                models.push(serde_json::json!({
                    "id": id,
                    "display_name": m.display_name,
                    "provider": p.id,
                    "account_id": account_id,
                    "thinking": true,
                    "tier": m.tier,
                }));
            }
        }
        Ok(serde_json::json!({ "models": models }))
    })
    .join();
    match result {
        Ok(Ok(v)) => v.to_string(),
        Ok(Err(e)) => error_json(e),
        Err(_) => error_json("model listing worker panicked"),
    }
}
