//! Gemini model catalog.
//!
//! Live discovery is authoritative. These stable CLI aliases are the offline
//! fallback because concrete preview IDs and account access change frequently.

pub const PROVIDER_ID: &str = "gemini";
pub const DISPLAY_NAME: &str = "Gemini (CLI)";

pub fn seed_models() -> serde_json::Value {
    serde_json::json!([
        model_json_with_name("auto", "Auto", 0),
        model_json_with_name("pro", "Gemini Pro", 1),
        model_json_with_name("flash", "Gemini Flash", 2),
        model_json_with_name("flash-lite", "Gemini Flash Lite", 3),
    ])
}

pub fn display_name(id: &str) -> String {
    match id {
        "auto" => "Auto".into(),
        "pro" => "Gemini Pro".into(),
        "flash" => "Gemini Flash".into(),
        "flash-lite" => "Gemini Flash Lite".into(),
        _ => id
            .split('-')
            .map(|part| {
                if part.eq_ignore_ascii_case("gemini") {
                    "Gemini".to_string()
                } else {
                    let mut chars = part.chars();
                    match chars.next() {
                        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                        None => String::new(),
                    }
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

pub fn model_json(id: &str, tier: i64) -> serde_json::Value {
    model_json_with_name(id, &display_name(id), tier)
}

pub fn model_json_with_name(id: &str, name: &str, tier: i64) -> serde_json::Value {
    let mut capabilities = vec!["code"];
    if id == "auto" || id == "pro" || id.contains("pro") {
        capabilities.push("reasoning");
    }
    serde_json::json!({
        "id": id,
        "display_name": name,
        "capabilities": capabilities,
        "tier": tier,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_uses_stable_cli_aliases() {
        let seed = seed_models();
        let ids: Vec<&str> = seed
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m.get("id")?.as_str())
            .collect();
        assert_eq!(ids, ["auto", "pro", "flash", "flash-lite"]);
    }

    #[test]
    fn discovered_ids_get_readable_names_and_reasoning_tags() {
        assert_eq!(
            display_name("gemini-3.1-pro-preview"),
            "Gemini 3.1 Pro Preview"
        );
        assert_eq!(display_name("custom-model"), "Custom Model");
        assert!(
            model_json("gemini-3.1-pro-preview", 0)["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "reasoning")
        );
    }
}
