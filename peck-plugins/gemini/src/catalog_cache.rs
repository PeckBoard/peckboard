//! Last-good model catalog cache backed by the plugin data store.

use serde_json::{Value, json};

use crate::host::{self, HostFn};

const COLLECTION: &str = "model_catalog";
const KEY: &str = "last_good";

pub fn store_last_good(models: &[Value]) {
    if models.is_empty() {
        return;
    }
    let _ = host::call_host(
        HostFn::StorePut,
        &json!({
            "collection": COLLECTION,
            "key": KEY,
            "data": {
                "fetched_at": now_secs(),
                "models": models,
            },
        }),
    );
}

pub fn load_last_good() -> Option<Vec<Value>> {
    let response = host::call_host(
        HostFn::StoreGet,
        &json!({ "collection": COLLECTION, "key": KEY }),
    )
    .ok()?;
    let value = response.get("value")?;
    if value.is_null() {
        return None;
    }
    let models = value.get("models")?.as_array()?.clone();
    (!models.is_empty()).then_some(models)
}

pub fn resolve_base(
    discovered: Option<Vec<Value>>,
    seed: Vec<Value>,
) -> (Vec<Value>, &'static str) {
    let (models, should_store, source) = pick_base(discovered, load_last_good(), seed);
    if should_store {
        store_last_good(&models);
    }
    (models, source)
}

pub fn pick_base(
    discovered: Option<Vec<Value>>,
    last_good: Option<Vec<Value>>,
    seed: Vec<Value>,
) -> (Vec<Value>, bool, &'static str) {
    if let Some(models) = discovered.filter(|models| !models.is_empty()) {
        return (models, true, "discovery");
    }
    if let Some(models) = last_good.filter(|models| !models.is_empty()) {
        return (models, false, "last_good");
    }
    (seed, false, "seed")
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str) -> Value {
        json!({ "id": id })
    }

    #[test]
    fn discovery_wins_and_is_cached() {
        let (models, store, source) = pick_base(
            Some(vec![model("live")]),
            Some(vec![model("cached")]),
            vec![model("seed")],
        );
        assert_eq!(models, [model("live")]);
        assert!(store);
        assert_eq!(source, "discovery");
    }

    #[test]
    fn failed_discovery_uses_last_good_then_seed() {
        let (models, store, source) =
            pick_base(None, Some(vec![model("cached")]), vec![model("seed")]);
        assert_eq!(models, [model("cached")]);
        assert!(!store);
        assert_eq!(source, "last_good");

        let (models, store, source) = pick_base(Some(vec![]), None, vec![model("seed")]);
        assert_eq!(models, [model("seed")]);
        assert!(!store);
        assert_eq!(source, "seed");
    }
}
