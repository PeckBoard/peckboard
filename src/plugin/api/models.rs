//! The selectable model catalog (`list_models`).

use std::sync::Arc;

use super::error_json;
use crate::db::Db;

/// `peckboard_list_models` — the model catalog a plugin may offer for
/// session creation, across every non-hidden provider. THINKING MODELS ONLY,
/// filtered server-side: a non-thinking model must not be selectable at all,
/// so the filter is not left to callers. Reads the same registry that backs
/// `GET /api/models`, but through the dynamic∪static union
/// (`list_providers_with_models_union_except`) so a registry-known model a
/// stale external catalog hides — `claude-fable-5` behind an older `claude`
/// CLI — stays listed. Metadata only: id, display name, provider, account
/// id, tier. Never credentials, tokens, or account material.
pub(crate) fn list_models_impl(
    db: &Db,
    registry: Option<Arc<crate::provider::registry::ProviderRegistry>>,
) -> String {
    let Some(registry) = registry else {
        return error_json("provider registry unavailable");
    };
    let db = db.clone();
    // Host functions run synchronously inside a plugin call (often on a tokio
    // worker); catalog resolution is async. Same isolation as
    // `perform_outbound_http`: a dedicated thread with its own runtime.
    let result = std::thread::spawn(move || -> Result<serde_json::Value, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("runtime: {e}"))?;
        rt.block_on(async move {
            let availability = registry
                .availability_snapshot(&db)
                .await
                .map_err(|e| e.to_string())?;
            let providers = catalog_union(&registry, &availability.hidden_providers).await;
            let mut models = Vec::new();
            for p in &providers {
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
    })
    .join();
    match result {
        Ok(Ok(v)) => v.to_string(),
        Ok(Err(e)) => error_json(e),
        Err(_) => error_json("model listing worker panicked"),
    }
}

/// How long a cached catalog is served without starting a refresh.
const CATALOG_FRESH: std::time::Duration = std::time::Duration::from_secs(15);

/// How long the first listing waits for the catalog before it answers with
/// an empty list (the build goes on in the background).
const FIRST_BUILD_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

fn catalog_building() -> &'static std::sync::Mutex<std::collections::HashSet<usize>> {
    static BUILDING: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<usize>>> =
        std::sync::OnceLock::new();
    BUILDING.get_or_init(Default::default)
}

struct CachedCatalog {
    /// The registry the catalog came from. A weak reference keeps the
    /// allocation (and so the address used as the key) from being reused
    /// while the entry exists.
    registry: std::sync::Weak<crate::provider::registry::ProviderRegistry>,
    hidden: Vec<String>,
    at: std::time::Instant,
    providers: Vec<crate::provider::registry::ProviderInfo>,
    refreshing: bool,
}

fn catalog_cache() -> &'static std::sync::Mutex<std::collections::HashMap<usize, CachedCatalog>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<usize, CachedCatalog>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The provider catalog a plugin's model list is built from, served from a
/// cache and refreshed in the background.
///
/// Building it probes every provider (CLI discovery, HTTP catalogs): tens of
/// seconds on an install with several providers and accounts, and a plugin
/// page asks for the model list every time it opens. So the first listing
/// builds the catalog, later ones answer from the cached copy at once, and a
/// copy older than [`CATALOG_FRESH`] starts one background rebuild: a new
/// account or model shows up on the listing after that rebuild. Availability
/// (hidden models, limits) is NOT cached; the caller applies it fresh.
async fn catalog_union(
    registry: &Arc<crate::provider::registry::ProviderRegistry>,
    hidden: &std::collections::HashSet<String>,
) -> Vec<crate::provider::registry::ProviderInfo> {
    let key = Arc::as_ptr(registry) as usize;
    let mut hidden_key: Vec<String> = hidden.iter().cloned().collect();
    hidden_key.sort();
    let cached = {
        let mut cache = catalog_cache().lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|_, e| e.registry.strong_count() > 0);
        match cache.get_mut(&key) {
            Some(e) if e.hidden == hidden_key => {
                let stale = e.at.elapsed() > CATALOG_FRESH && !e.refreshing;
                if stale {
                    e.refreshing = true;
                }
                Some((e.providers.clone(), stale))
            }
            _ => None,
        }
    };
    match cached {
        Some((providers, false)) => providers,
        Some((providers, true)) => {
            let registry = registry.clone();
            let hidden = hidden.clone();
            let spawned = std::thread::Builder::new()
                .name("plugin-model-catalog".into())
                .spawn(move || {
                    let fresh = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .ok()
                        .map(|rt| {
                            rt.block_on(registry.list_providers_with_models_union_except(&hidden))
                        });
                    let mut cache = catalog_cache().lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(e) = cache.get_mut(&key) {
                        e.refreshing = false;
                        if let (Some(fresh), true) = (fresh, e.hidden == hidden_key) {
                            e.providers = fresh;
                            e.at = std::time::Instant::now();
                        }
                    }
                });
            if spawned.is_err()
                && let Some(e) = catalog_cache()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_mut(&key)
            {
                e.refreshing = false;
            }
            providers
        }
        None => {
            // First listing (or the hidden set changed): build in the
            // background and wait a short while for it. A plugin call has a
            // deadline (15 s by default) and the page behind it its own
            // timeout, while a cold build can take longer than both; then
            // the answer is an empty list now and the real one on the next
            // call, instead of a call that never returns.
            let start = {
                let mut building = catalog_building().lock().unwrap_or_else(|e| e.into_inner());
                building.insert(key)
            };
            if start {
                let registry = registry.clone();
                let hidden = hidden.clone();
                let hidden_key = hidden_key.clone();
                let spawned = std::thread::Builder::new()
                    .name("plugin-model-catalog".into())
                    .spawn(move || {
                        let built = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .ok()
                            .map(|rt| {
                                rt.block_on(
                                    registry.list_providers_with_models_union_except(&hidden),
                                )
                            });
                        if let Some(providers) = built {
                            catalog_cache()
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(
                                    key,
                                    CachedCatalog {
                                        registry: Arc::downgrade(&registry),
                                        hidden: hidden_key,
                                        at: std::time::Instant::now(),
                                        providers,
                                        refreshing: false,
                                    },
                                );
                        }
                        catalog_building()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&key);
                    });
                if spawned.is_err() {
                    catalog_building()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&key);
                    return Vec::new();
                }
            }
            let waited = std::time::Instant::now();
            loop {
                if let Some(e) = catalog_cache()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&key)
                    && e.hidden == hidden_key
                {
                    return e.providers.clone();
                }
                let building = catalog_building()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains(&key);
                if !building || waited.elapsed() >= FIRST_BUILD_WAIT {
                    return Vec::new();
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        }
    }
}
