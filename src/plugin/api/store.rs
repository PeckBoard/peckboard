//! The plugin document store (`store_put` / `get` / `list` / `delete` /
//! `put_if_absent`).

use serde::Deserialize;

use super::context::LiveHost;
use super::{decode_doc, encode_doc, error_json, validate_id};
use crate::db::Db;
use crate::plugin::session_control_auth as consents;

#[derive(Deserialize)]
struct StorePutRequest {
    collection: String,
    key: String,
    data: serde_json::Value,
}

#[derive(Deserialize)]
struct StorePutIfAbsentRequest {
    collection: String,
    key: String,
    data: serde_json::Value,
    /// Steal an existing row older than this many seconds (0 = never).
    #[serde(default)]
    ttl_secs: u64,
}

#[derive(Deserialize)]
struct StoreKeyRequest {
    collection: String,
    key: String,
}

#[derive(Deserialize)]
struct StoreListRequest {
    collection: String,
}

/// Announce an effective store write through the late-bound [`LiveHost`]
/// (if any), so open plugin pages can refresh on change instead of polling.
fn notify_store_changed(live: Option<&dyn LiveHost>, plugin_id: &str, collection: &str) {
    if let Some(live) = live {
        live.notify_plugin_data(plugin_id.to_string(), collection.to_string());
    }
}
pub(crate) fn store_put_impl(
    db: &Db,
    plugin_id: &str,
    input: &str,
    live: Option<&dyn LiveHost>,
) -> String {
    let req: StorePutRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    for (label, v) in [("collection", &req.collection), ("key", &req.key)] {
        if let Err(e) = validate_id(label, v) {
            return error_json(e);
        }
    }
    let data = match encode_doc(&req.data) {
        Ok(d) => d,
        Err(e) => return error_json(e),
    };
    // The embedded session-control's consent records go to core's table.
    if let Some(k) = consents::redirected(plugin_id, req.collection.trim(), req.key.trim()) {
        return match consents::put_redirected(db, plugin_id, &k, &req.data) {
            Ok(()) => serde_json::json!({ "ok": true }).to_string(),
            Err(e) => error_json(e),
        };
    }
    match db.plugin_store_put_blocking(plugin_id, req.collection.trim(), req.key.trim(), &data) {
        Ok(()) => {
            notify_store_changed(live, plugin_id, req.collection.trim());
            serde_json::json!({ "ok": true }).to_string()
        }
        Err(e) => error_json(e),
    }
}

/// Atomic put-if-absent — the cross-instance mutex/lease for plugins that
/// opt in to manifest `concurrency` (pooled instances share no guest memory
/// to lock with). `acquired: true` means this caller owns the key until it
/// deletes it or, when `ttl_secs > 0`, a later caller steals it stale.
pub(crate) fn store_put_if_absent_impl(
    db: &Db,
    plugin_id: &str,
    input: &str,
    live: Option<&dyn LiveHost>,
) -> String {
    let req: StorePutIfAbsentRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    for (label, v) in [("collection", &req.collection), ("key", &req.key)] {
        if let Err(e) = validate_id(label, v) {
            return error_json(e);
        }
    }
    let data = match encode_doc(&req.data) {
        Ok(d) => d,
        Err(e) => return error_json(e),
    };
    match db.plugin_store_put_if_absent_blocking(
        plugin_id,
        req.collection.trim(),
        req.key.trim(),
        &data,
        req.ttl_secs,
    ) {
        Ok(acquired) => {
            if acquired {
                notify_store_changed(live, plugin_id, req.collection.trim());
            }
            serde_json::json!({ "acquired": acquired }).to_string()
        }
        Err(e) => error_json(e),
    }
}

pub(crate) fn store_get_impl(db: &Db, plugin_id: &str, input: &str) -> String {
    let req: StoreKeyRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    if let Some(k) = consents::redirected(plugin_id, req.collection.trim(), req.key.trim()) {
        return match consents::get_redirected(db, plugin_id, &k) {
            Ok(v) => {
                serde_json::json!({ "value": v.unwrap_or(serde_json::Value::Null) }).to_string()
            }
            Err(e) => error_json(e),
        };
    }
    match db.plugin_store_get_blocking(plugin_id, req.collection.trim(), req.key.trim()) {
        Ok(raw) => serde_json::json!({ "value": decode_doc(raw) }).to_string(),
        Err(e) => error_json(e),
    }
}

pub(crate) fn store_list_impl(db: &Db, plugin_id: &str, input: &str) -> String {
    let req: StoreListRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    if let Some(kind) = consents::redirected_collection(plugin_id, req.collection.trim()) {
        return match consents::list_redirected(db, plugin_id, kind) {
            Ok(rows) => {
                let items: Vec<serde_json::Value> = rows
                    .into_iter()
                    .map(|(key, value)| serde_json::json!({ "key": key, "value": value }))
                    .collect();
                serde_json::json!({ "items": items }).to_string()
            }
            Err(e) => error_json(e),
        };
    }
    match db.plugin_store_list_blocking(plugin_id, req.collection.trim()) {
        Ok(rows) => {
            let items: Vec<serde_json::Value> = rows
                .into_iter()
                .map(|(key, raw)| serde_json::json!({ "key": key, "value": decode_doc(Some(raw)) }))
                .collect();
            serde_json::json!({ "items": items }).to_string()
        }
        Err(e) => error_json(e),
    }
}

pub(crate) fn store_delete_impl(
    db: &Db,
    plugin_id: &str,
    input: &str,
    live: Option<&dyn LiveHost>,
) -> String {
    let req: StoreKeyRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    if let Some(k) = consents::redirected(plugin_id, req.collection.trim(), req.key.trim()) {
        return match consents::delete_redirected(db, plugin_id, &k) {
            Ok(deleted) => serde_json::json!({ "deleted": deleted }).to_string(),
            Err(e) => error_json(e),
        };
    }
    match db.plugin_store_delete_blocking(plugin_id, req.collection.trim(), req.key.trim()) {
        Ok(deleted) => {
            if deleted {
                notify_store_changed(live, plugin_id, req.collection.trim());
            }
            serde_json::json!({ "deleted": deleted }).to_string()
        }
        Err(e) => error_json(e),
    }
}
