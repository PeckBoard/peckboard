use peck_provider_runner::{Hooks, run};
use peckboard_gemini_plugin as provider;

fn main() -> std::io::Result<()> {
    run(
        "gemini",
        env!("CARGO_PKG_VERSION"),
        Hooks {
            registration: provider::registration,
            manifest_json: provider::manifest_json,
            refresh_models: provider::refresh_models,
            send: provider::send_turn,
            base_prompt: None,
            interrupt_frame: None,
        },
    )
}
