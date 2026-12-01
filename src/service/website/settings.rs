//! "Let the websites make changes directly" (Settings → Marketplace → Website account), and the
//! allow-list of direct action kinds.

use peckboard_skill_format::actions::{ActionClass, ActionKind, CLASSIFICATION};
use serde::Serialize;
use serde_json::{Value, json};

use crate::db::Db;

const SETTINGS_ID: &str = "core.website";
const DIRECT_KEY: &str = "direct";
const ALLOWED_KEY: &str = "allowed";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebsiteSettings {
    /// Signed-in websites may make the small (direct-class) changes without
    /// a confirmation here. Off: every action waits for an admin, and the
    /// dashboard is not sent to the website.
    pub direct: bool,
    /// Which direct kinds that covers.
    pub allowed: Vec<ActionKind>,
}

/// Every kind that can ever run directly.
pub fn direct_kinds() -> Vec<ActionKind> {
    CLASSIFICATION
        .iter()
        .filter(|(_, c)| *c == ActionClass::Direct)
        .map(|(k, _)| *k)
        .collect()
}

impl Default for WebsiteSettings {
    /// On, for every direct kind (owner decision, 2026-12-01). It only ever
    /// applies to a sign-in whose browser key an admin approved here.
    fn default() -> Self {
        Self {
            direct: true,
            allowed: direct_kinds(),
        }
    }
}

pub async fn load(db: &Db) -> anyhow::Result<WebsiteSettings> {
    let stored = db.list_plugin_settings(SETTINGS_ID).await?;
    let mut out = WebsiteSettings::default();
    if let Some(v) = stored.get(DIRECT_KEY) {
        // A stored value that is not a boolean means off, never on.
        out.direct = v.as_bool().unwrap_or(false);
    }
    if let Some(list) = stored.get(ALLOWED_KEY).and_then(Value::as_array) {
        let direct = direct_kinds();
        out.allowed = list
            .iter()
            .filter_map(|v| v.as_str().and_then(ActionKind::parse))
            .filter(|k| direct.contains(k))
            .collect();
    }
    Ok(out)
}

/// Change either setting. `allowed` may only name direct-class kinds.
pub async fn save(
    db: &Db,
    direct: Option<bool>,
    allowed: Option<Vec<String>>,
) -> Result<WebsiteSettings, String> {
    let internal = |e: anyhow::Error| {
        tracing::warn!("website settings: {e:#}");
        "The setting could not be saved.".to_string()
    };
    if let Some(list) = &allowed {
        let direct_ok = direct_kinds();
        if let Some(bad) = list
            .iter()
            .find(|s| !ActionKind::parse(s).is_some_and(|k| direct_ok.contains(&k)))
        {
            return Err(format!("'{bad}' can't be allowed to run directly"));
        }
        db.set_plugin_setting(SETTINGS_ID, ALLOWED_KEY, &json!(list))
            .await
            .map_err(internal)?;
    }
    if let Some(direct) = direct {
        db.set_plugin_setting(SETTINGS_ID, DIRECT_KEY, &json!(direct))
            .await
            .map_err(internal)?;
    }
    load(db).await.map_err(internal)
}
