use peck_provider_runner::{Hooks, run};
use peckboard_claude_plugin as provider;

fn main() -> std::io::Result<()> {
    run(
        "claude",
        env!("CARGO_PKG_VERSION"),
        Hooks {
            registration: provider::registration,
            manifest_json: provider::manifest_json,
            refresh_models: provider::refresh_models,
            send: provider::send_turn,
            base_prompt: Some(provider::base_prompt),
            interrupt_frame: Some(provider::interrupt_frame),
        },
    )
}
