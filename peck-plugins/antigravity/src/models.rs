use std::collections::HashSet;

use serde_json::{Value, json};

use crate::{DEFAULT_MODEL, DISPLAY_NAME, host};

const COLLECTION: &str = "model_catalog";

pub fn default_model() -> Value {
    model_entry(DEFAULT_MODEL, "CLI default")
}

fn model_entry(id: &str, name: &str) -> Value {
    json!({
        "id": id,
        "display_name": format!("{name} ({DISPLAY_NAME})"),
        "capabilities": ["code"],
        "tier": 0
    })
}

pub fn catalog(discover: impl FnOnce(&str) -> Option<Value>) -> Vec<Value> {
    let cli = host::cli_path();
    let mut models = vec![default_model()];
    if let Some(advertised) = discover(&cli)
        .as_ref()
        .map(advertised)
        .filter(|models| !models.is_empty())
    {
        store(&cli, &advertised);
        models.extend(advertised);
    } else if let Ok(result) = host::store_get(&json!({"collection": COLLECTION, "key": cli}))
        && let Some(advertised) = result["value"].as_array()
    {
        models.extend(advertised.iter().cloned());
    }
    models
}

pub fn remember(cli: &str, session: &Value) {
    let models = advertised(session);
    if !models.is_empty() {
        store(cli, &models);
    }
}

fn store(cli: &str, models: &[Value]) {
    let _ = host::store_put(&json!({
        "collection": COLLECTION, "key": cli, "data": models
    }));
}

fn advertised(session: &Value) -> Vec<Value> {
    let (values, id_key) = match config_option(session, "model") {
        Some(option) => (select_values(option), "value"),
        None => (
            array(&session["models"]["availableModels"])
                .iter()
                .collect(),
            "modelId",
        ),
    };
    let mut seen = HashSet::from([DEFAULT_MODEL]);
    values
        .into_iter()
        .filter_map(|option| {
            let id = option[id_key].as_str()?;
            if id.is_empty()
                || id.contains('@')
                || id.chars().any(|c| c.is_whitespace() || c.is_control())
                || !seen.insert(id)
            {
                return None;
            }
            let name = option["name"]
                .as_str()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(id);
            Some(model_entry(id, name))
        })
        .collect()
}

pub fn current_model(session: &Value) -> Option<&str> {
    config_option(session, "model")
        .and_then(|option| option["currentValue"].as_str())
        .or_else(|| session["models"]["currentModelId"].as_str())
}

pub fn model_selection(
    session: &Value,
    session_id: &str,
    model: &str,
) -> Result<Option<(&'static str, Value)>, String> {
    if model == DEFAULT_MODEL || current_model(session) == Some(model) {
        return Ok(None);
    }
    if let Some(option) = config_option(session, "model")
        && let Some(config_id) = option["id"].as_str()
        && select_values(option)
            .iter()
            .any(|value| value["value"].as_str() == Some(model))
    {
        return Ok(Some((
            "session/set_config_option",
            json!({"sessionId": session_id, "configId": config_id, "value": model}),
        )));
    }
    if config_option(session, "model").is_none()
        && array(&session["models"]["availableModels"])
            .iter()
            .any(|option| option["modelId"].as_str() == Some(model))
    {
        return Ok(Some((
            "session/set_model",
            json!({"sessionId": session_id, "modelId": model}),
        )));
    }
    Err(format!(
        "Antigravity does not offer model '{model}' for this session"
    ))
}

pub fn effort_selection(session: &Value, session_id: &str, effort: &str) -> Option<Value> {
    let option = config_option(session, "thought_level")?;
    let value = select_values(option).into_iter().find_map(|entry| {
        let value = entry["value"].as_str()?;
        let name = entry["name"].as_str().unwrap_or_default();
        (value.eq_ignore_ascii_case(effort) || name.eq_ignore_ascii_case(effort)).then_some(value)
    })?;
    if option["currentValue"].as_str() == Some(value) {
        return None;
    }
    Some(json!({
        "sessionId": session_id, "configId": option["id"].as_str()?, "value": value
    }))
}

fn config_option<'a>(session: &'a Value, category: &str) -> Option<&'a Value> {
    array(&session["configOptions"]).iter().find(|option| {
        option["type"] == "select"
            && (option["category"].as_str() == Some(category)
                || option["id"].as_str() == Some(category))
    })
}

fn select_values(option: &Value) -> Vec<&Value> {
    array(&option["options"])
        .iter()
        .flat_map(|entry| {
            if entry["options"].is_array() {
                array(&entry["options"]).iter().collect::<Vec<_>>()
            } else {
                vec![entry]
            }
        })
        .collect()
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}
