//! Read Gemini provider settings through the plugin host.

use serde_json::{Value, json};

use crate::host::{self, HostFn};

pub fn value(key: &str) -> Option<Value> {
    let response = host::call_host(HostFn::GetPluginSetting, &json!({ "key": key })).ok()?;
    let value = response.get("value")?;
    (!value.is_null()).then(|| value.clone())
}

pub fn str(key: &str) -> Option<String> {
    value(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn bool(key: &str, default: bool) -> bool {
    value(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

pub fn str_list(key: &str) -> Vec<String> {
    match value(key) {
        Some(Value::Array(values)) => values
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        Some(Value::String(value)) if !value.trim().is_empty() => {
            vec![value.trim().to_string()]
        }
        _ => Vec::new(),
    }
}

pub fn cli_path(default: &str) -> String {
    str("cli_path").unwrap_or_else(|| default.to_string())
}

pub fn probe_stdout(
    command: &str,
    args: &[&str],
    stdin: Option<&str>,
    cwd: Option<&str>,
    timeout_ms: u64,
) -> Option<String> {
    let mut request = json!({
        "command": command,
        "args": args,
        "timeout_ms": timeout_ms,
    });
    if let Some(stdin) = stdin {
        request["stdin"] = json!(stdin);
    }
    if let Some(cwd) = cwd {
        request["cwd"] = json!(cwd);
    }

    let response = host::call_host(HostFn::ProviderProbe, &request).ok()?;
    response.get("stdout")?.as_str().map(str::to_string)
}

pub fn merge_catalog(
    base: Vec<Value>,
    extra: Vec<String>,
    make: impl Fn(&str, i64) -> Value,
) -> Vec<Value> {
    let mut models = base;
    let mut seen: Vec<String> = models
        .iter()
        .filter_map(|model| model.get("id")?.as_str().map(str::to_string))
        .collect();

    for raw in extra {
        let id = raw
            .trim()
            .strip_prefix("gemini:")
            .unwrap_or(raw.trim())
            .trim();
        if id.is_empty() || seen.iter().any(|known| known == id) {
            continue;
        }
        seen.push(id.to_string());
        models.push(make(id, models.len() as i64));
    }
    models
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extras_are_normalized_and_deduplicated() {
        let base = vec![json!({ "id": "auto" })];
        let merged = merge_catalog(
            base,
            vec![
                "auto".into(),
                "gemini:gemini-next".into(),
                "gemini-next".into(),
            ],
            |id, tier| json!({ "id": id, "tier": tier }),
        );
        assert_eq!(
            merged,
            [
                json!({ "id": "auto" }),
                json!({ "id": "gemini-next", "tier": 1 })
            ]
        );
    }
}
