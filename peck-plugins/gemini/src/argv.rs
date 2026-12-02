pub const DEFAULT_MODEL: &str = "auto";

pub fn effective_model(model: &str) -> &str {
    let bare = model.strip_prefix("gemini:").unwrap_or(model).trim();
    if bare.is_empty() { DEFAULT_MODEL } else { bare }
}

pub fn compose_prompt(system_prompt: &str, user_prompt: &str, first_turn: bool) -> String {
    if first_turn && !system_prompt.trim().is_empty() {
        format!(
            "<peckboard_system_instructions>\n{}\n</peckboard_system_instructions>\n\n{}",
            system_prompt.trim(),
            user_prompt
        )
    } else {
        user_prompt.to_string()
    }
}

pub fn build_cli_args(
    model: &str,
    prompt: &str,
    conversation_id: Option<&str>,
    system_prompt: &str,
) -> Vec<String> {
    let mut args = vec![
        "--prompt".to_string(),
        compose_prompt(system_prompt, prompt, conversation_id.is_none()),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--model".to_string(),
        effective_model(model).to_string(),
    ];
    if let Some(id) = conversation_id.map(str::trim).filter(|id| !id.is_empty()) {
        args.push("--resume".to_string());
        args.push(id.to_string());
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_uses_headless_streaming_and_strips_provider_prefix() {
        let args = build_cli_args(
            "gemini:gemini-3.1-pro-preview",
            "fix it",
            None,
            "Be concise.",
        );
        assert_eq!(
            args,
            [
                "--prompt",
                "<peckboard_system_instructions>\nBe concise.\n</peckboard_system_instructions>\n\nfix it",
                "--output-format",
                "stream-json",
                "--model",
                "gemini-3.1-pro-preview",
            ]
        );
    }

    #[test]
    fn resume_uses_init_session_id_and_does_not_repeat_system_prompt() {
        let args = build_cli_args("gemini:auto", "continue", Some("session-123"), "rules");
        assert_eq!(args[1], "continue");
        assert_eq!(&args[6..], ["--resume", "session-123"]);
    }

    #[test]
    fn empty_model_uses_auto_alias() {
        assert_eq!(effective_model("gemini:"), "auto");
    }
}
