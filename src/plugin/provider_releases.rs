//! Activation of signed provider releases and rollback to the previous working version.

use std::sync::Arc;

use anyhow::{Context, Result, ensure};

use crate::plugin::crates::{self, BUNDLED_VERSION, INSTALL_LOCK, ProviderSelection};
use crate::plugin::provider_packages::{PackageStore, StagedProvider};
use crate::provider::crate_provider::{self, PreparedProvider};
use crate::state::AppState;

pub(crate) async fn install(state: Arc<AppState>, staged: StagedProvider) -> Result<String> {
    let id = staged.id.clone();
    let version = staged.version.clone();
    let prepared = PreparedProvider::probe(staged).await?;

    tokio::spawn(async move {
        let _lock = INSTALL_LOCK.lock().await;
        let mut config = crates::installed_config(&state.db)
            .await?
            .unwrap_or_default();
        let active = state.provider_registry.get_provider(&id).await;
        let previous = config
            .ids
            .contains(&id)
            .then(|| {
                active
                    .as_ref()
                    .and_then(|provider| provider.provider_release())
                    .map(|(version, _)| version.to_owned())
                    .or_else(|| crates::hooks_for(&id).map(|_| BUNDLED_VERSION.to_owned()))
            })
            .flatten();
        if previous.as_deref() == Some(&version) {
            return Ok(version);
        }
        if let Some(previous) = previous.as_deref().filter(|v| *v != BUNDLED_VERSION) {
            ensure!(
                super::registry::is_newer(&version, previous),
                "provider '{id}' already runs a newer release ({previous})"
            );
        }

        config.ids.insert(id.clone());
        config.provider_releases.insert(
            id.clone(),
            ProviderSelection {
                current: version.clone(),
                previous,
            },
        );
        crates::save_config(&state.db, &config).await?;
        prepared
            .register(
                &state.provider_registry,
                state.plugins.clone(),
                &state.db,
                false,
            )
            .await;
        changed(&state, &id);
        Ok(version)
    })
    .await?
}

pub(crate) async fn rollback(state: Arc<AppState>, id: String) -> Result<String> {
    tokio::spawn(async move {
        let _lock = INSTALL_LOCK.lock().await;
        let mut config = crates::installed_config(&state.db)
            .await?
            .unwrap_or_default();
        ensure!(config.ids.contains(&id), "provider '{id}' is not installed");
        let selection = config
            .provider_releases
            .get(&id)
            .and_then(|selection| selection.previous.clone())
            .context("no previous provider version is available")?;
        if selection == BUNDLED_VERSION {
            let hooks = crates::hooks_for(&id).context("bundled provider is unavailable")?;
            config.provider_releases.remove(&id);
            crates::save_config(&state.db, &config).await?;
            crate_provider::register_crate_provider(
                &state.provider_registry,
                state.plugins.clone(),
                &state.db,
                hooks,
            )
            .await;
        } else {
            let store = PackageStore::new(&state.plugins.data_dir());
            let prepared = PreparedProvider::probe(store.local(&id, &selection).await?).await?;
            config.provider_releases.insert(
                id.clone(),
                ProviderSelection {
                    current: selection.clone(),
                    previous: None,
                },
            );
            crates::save_config(&state.db, &config).await?;
            prepared
                .register(
                    &state.provider_registry,
                    state.plugins.clone(),
                    &state.db,
                    false,
                )
                .await;
        }
        changed(&state, &id);
        Ok(selection)
    })
    .await?
}

pub(crate) fn changed(state: &AppState, id: &str) {
    state
        .broadcaster
        .broadcast(crate::ws::broadcaster::WsEvent {
            event_type: "plugin-approval".into(),
            session_id: String::new(),
            data: serde_json::json!({"plugin": id, "status": "approved"}),
        });
}
