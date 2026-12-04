use peck_provider_runner::{Hooks, run};
use peckboard_codex_plugin as provider;

fn main() -> std::io::Result<()> {
    run(
        "codex",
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
