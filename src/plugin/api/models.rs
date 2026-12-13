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
            let hidden = &availability.hidden_providers;
            let providers = registry
                .list_providers_with_models_union_except(hidden)
                .await;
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
