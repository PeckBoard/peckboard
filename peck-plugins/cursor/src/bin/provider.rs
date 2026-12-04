use peck_provider_runner::{Hooks, run};
use peckboard_cursor_plugin as provider;

fn main() -> std::io::Result<()> {
    run(
        "cursor",
        env!("CARGO_PKG_VERSION"),
        Hooks {
            registration: provider::registration,
            manifest_json: provider::manifest_json,
            refresh_models: provider::refresh_models,
            send: provider::send_turn,
            base_prompt: Some(provider::base_prompt),
            interrupt_frame: None,
        },
    )
}
