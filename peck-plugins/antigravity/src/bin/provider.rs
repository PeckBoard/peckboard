use peck_provider_runner::{Hooks, run};
use peckboard_antigravity_plugin as provider;

fn main() -> std::io::Result<()> {
    run(
        "antigravity",
        env!("CARGO_PKG_VERSION"),
        Hooks {
            registration: provider::registration,
            manifest_json: provider::manifest_json,
            refresh_models: || {
                provider::refresh_packaged_models(|executable, _cwd| {
                    #[allow(
                        clippy::disallowed_methods,
                        reason = "The ACP child inherits the verified provider runner's sandbox."
                    )]
                    let mut cmd = std::process::Command::new(executable);
                    cmd.arg("acp");
                    cmd
                })
            },
            send: provider::send_turn,
            base_prompt: None,
            interrupt_frame: None,
        },
    )
}
