//! A plugin's own settings namespace (`get` / `set` / `list`).

use serde::Deserialize;

use super::error_json;
use crate::db::Db;

/// JSON request for `peckboard_get_plugin_setting` and (the key half of)
/// `peckboard_set_plugin_setting`.
#[derive(Deserialize)]
struct GetPluginSettingRequest {
    key: String,
}

/// JSON request for `peckboard_set_plugin_setting`. A missing or `null`
/// `value` deletes the key (matching the `set_plugin_settings_batch`
/// convention), so the schema default — if any — takes over.
#[derive(Deserialize)]
struct SetPluginSettingRequest {
    key: String,
    #[serde(default)]
    value: serde_json::Value,
}

/// Largest setting key Peckboard will accept from a plugin. Keeps a
/// misbehaving plugin from filling the `plugin_settings` table with
/// pathological keys; comfortably larger than any real key name.
pub(in crate::plugin) const MAX_SETTING_KEY_LEN: usize = 256;

/// Largest serialized setting value (in bytes) a plugin may store. API
/// keys and small JSON blobs are tiny; this caps a runaway plugin without
/// constraining legitimate use.
pub(in crate::plugin) const MAX_SETTING_VALUE_LEN: usize = 64 * 1024;

/// Reject empty / oversized setting keys before they reach the DB.
fn validate_setting_key(key: &str) -> Result<(), String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("key is required".to_string());
    }
    if key.len() > MAX_SETTING_KEY_LEN {
        return Err(format!(
            "key too long: {} bytes (max {MAX_SETTING_KEY_LEN})",
            key.len()
        ));
    }
    Ok(())
}

/// `peckboard_get_plugin_setting` — read one of the calling plugin's own
/// stored settings (read, namespaced to `plugin_id`).
///
/// Returns the value verbatim — the calling plugin owns this data and needs
/// the real value (e.g. to verify an API key it stored). `{"value": null}`
/// when the key is unset. Never logs the value.
pub(crate) fn get_plugin_setting_impl(db: &Db, plugin_id: &str, input: &str) -> String {
    let req: GetPluginSettingRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    if let Err(e) = validate_setting_key(&req.key) {
        return error_json(e);
    }
    match db.get_plugin_setting_blocking(plugin_id, req.key.trim()) {
        Ok(value) => serde_json::json!({ "value": value }).to_string(),
        Err(e) => error_json(e),
    }
}
/// `peckboard_set_plugin_setting` — write one of the calling plugin's own
/// stored settings (write, namespaced to `plugin_id`).
///
/// A `null` (or omitted) value deletes the key. Rejects oversized
/// keys/values so a misbehaving plugin can't bloat the table. Returns
/// `{"ok": true}` on success. Never logs the value.
pub(crate) fn set_plugin_setting_impl(db: &Db, plugin_id: &str, input: &str) -> String {
    let req: SetPluginSettingRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    if let Err(e) = validate_setting_key(&req.key) {
        return error_json(e);
    }
    // Bound the stored value. `serde_json::to_string` only fails on
    // non-serializable values, which a parsed `Value` never is.
    if let Ok(encoded) = serde_json::to_string(&req.value)
        && encoded.len() > MAX_SETTING_VALUE_LEN
    {
        return error_json(format!(
            "value too large: {} bytes (max {MAX_SETTING_VALUE_LEN})",
            encoded.len()
        ));
    }
    match db.set_plugin_setting_blocking(plugin_id, req.key.trim(), &req.value) {
        Ok(()) => serde_json::json!({ "ok": true }).to_string(),
        Err(e) => error_json(e),
    }
}

/// `peckboard_list_plugin_settings` — list all of the calling plugin's own
/// stored settings as a `key → value` object (read, namespaced to
/// `plugin_id`). Values are returned verbatim; never logs them.
pub(crate) fn list_plugin_settings_impl(db: &Db, plugin_id: &str) -> String {
    match db.list_plugin_settings_blocking(plugin_id) {
        Ok(settings) => serde_json::json!({ "settings": settings }).to_string(),
        Err(e) => error_json(e),
    }
}
