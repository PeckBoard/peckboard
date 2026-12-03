use std::sync::Arc;

use peckboard::provider::agent::{AgentProvider, SendMessageContext};
use peckboard::provider::registry::{ProviderInfo, ProviderRegistry, standard_effort_levels};
use peckboard::provider::stream::ModelInfo;

pub const MODEL: &str = "rejecting:fixture";
pub const ERROR: &str = "fixture provider rejected dispatch";

struct RejectingProvider;

#[async_trait::async_trait]
impl AgentProvider for RejectingProvider {
    fn id(&self) -> &str {
        "rejecting"
    }

    async fn send_message(&self, _ctx: SendMessageContext) -> anyhow::Result<()> {
        anyhow::bail!(ERROR)
    }

    async fn cancel(&self, _session_id: &str) {}
    async fn interrupt(&self, _session_id: &str) {}
    async fn write_stdin(&self, _session_id: &str, _text: &str) -> bool {
        false
    }
    async fn is_running(&self, _session_id: &str) -> bool {
        false
    }
    async fn cleanup(&self) {}
    async fn shutdown(&self) {}
}

pub async fn register(registry: &ProviderRegistry) {
    registry
        .register(
            Arc::new(RejectingProvider),
            ProviderInfo {
                id: "rejecting".into(),
                display_name: "Rejecting fixture".into(),
                models: vec![ModelInfo {
                    id: "fixture".into(),
                    display_name: "Rejecting fixture".into(),
                    capabilities: vec!["tools".into()],
                    tier: 1,
                }],
                effort_levels: standard_effort_levels(),
                capabilities: Default::default(),
            },
        )
        .await;
}
