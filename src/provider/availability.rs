//! Shared model eligibility and opt-in failover. Catalog rank is deliberately
//! not an equivalence relation: cross-provider peers must be configured.
use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::registry::{DEMO_MODEL_ID, ProviderRegistry, is_demo_model, split_model_account};
use crate::db::Db;

const KEY: &str = "model_availability";

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FailoverScope {
    #[default]
    SameProvider,
    EquivalentProviders,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AvailabilitySettings {
    pub automatic_failover: bool,
    pub scope: FailoverScope,
    pub hidden_models: Vec<String>,
    pub disabled_providers: Vec<String>,
    /// Provider-qualified account keys: "codex@account-id".
    pub disabled_accounts: Vec<String>,
    /// Ordered groups of provider-qualified base model ids.
    pub equivalence_groups: Vec<Vec<String>>,
}

impl AvailabilitySettings {
    pub fn validate(&self) -> Result<(), String> {
        if self.hidden_models.len() + self.disabled_providers.len() + self.disabled_accounts.len()
            > 4096
            || self.equivalence_groups.len() > 256
        {
            return Err("too many model availability rules".into());
        }
        for value in self
            .hidden_models
            .iter()
            .chain(self.disabled_providers.iter())
            .chain(self.disabled_accounts.iter())
            .chain(self.equivalence_groups.iter().flatten())
        {
            if value.is_empty() || value.len() > 240 || value.trim() != value {
                return Err(
                    "availability ids must be non-empty, trimmed and at most 240 bytes".into(),
                );
            }
        }
        if self.disabled_accounts.iter().any(|a| {
            !a.split_once('@')
                .is_some_and(|(p, a)| !p.is_empty() && !a.is_empty())
        }) {
            return Err("disabled accounts must use provider@account-id".into());
        }
        let mut assigned = HashSet::new();
        for group in &self.equivalence_groups {
            if group.len() < 2 || group.len() > 64 {
                return Err("an equivalence group needs 2–64 models".into());
            }
            for model in group {
                if !model.contains(':')
                    || split_model_account(model).1.is_some()
                    || !assigned.insert(model)
                {
                    return Err("equivalence groups require unique provider:base-model ids without accounts".into());
                }
            }
        }
        Ok(())
    }

    pub fn policy(&self) -> FailoverPolicy {
        if !self.automatic_failover {
            FailoverPolicy::Disabled
        } else {
            match self.scope {
                FailoverScope::SameProvider => FailoverPolicy::SameProvider,
                FailoverScope::EquivalentProviders => FailoverPolicy::EquivalentProviders,
            }
        }
    }

    pub async fn load(db: &Db) -> anyhow::Result<Self> {
        let db = db.clone();
        tokio::task::spawn_blocking(move || {
            let raw = db
                .plugin_store_get_blocking(
                    crate::routes::settings::SETTINGS_NS,
                    crate::routes::settings::SETTINGS_COLLECTION,
                    KEY,
                )
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let settings: Self = match raw {
                Some(raw) => serde_json::from_str(&raw)?,
                None => Self::default(),
            };
            settings.validate().map_err(anyhow::Error::msg)?;
            Ok(settings)
        })
        .await?
    }

    pub async fn save(&self, db: &Db) -> anyhow::Result<()> {
        self.validate().map_err(anyhow::Error::msg)?;
        let raw = serde_json::to_string(self)?;
        let db = db.clone();
        tokio::task::spawn_blocking(move || {
            db.plugin_store_put_blocking(
                crate::routes::settings::SETTINGS_NS,
                crate::routes::settings::SETTINGS_COLLECTION,
                KEY,
                &raw,
            )
            .map_err(|e| anyhow::anyhow!("{e}"))
        })
        .await?
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailoverPolicy {
    Disabled,
    SameProvider,
    EquivalentProviders,
    /// Reviews may use peers independently of the ordinary failover toggle.
    Review,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableReason {
    HiddenProvider,
    HiddenModel,
    DisabledProvider,
    DisabledAccount,
    UnknownModel,
    RateLimit,
    Capacity,
    AuthRequired,
    SettingsUnavailable,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelUnavailable {
    pub model: String,
    pub reason: UnavailableReason,
    pub message: String,
    pub retry_at: Option<DateTime<Utc>>,
}

impl std::fmt::Display for ModelUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.model, self.message)
    }
}
impl std::error::Error for ModelUnavailable {}

impl ModelUnavailable {
    pub(crate) fn settings_error(model: &str, error: anyhow::Error) -> Self {
        Self {
            model: canonical(model),
            reason: UnavailableReason::SettingsUnavailable,
            message: format!("could not read model availability: {error}"),
            retry_at: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelAvailability {
    pub available: bool,
    pub reason: Option<UnavailableReason>,
    pub message: Option<String>,
    pub retry_at: Option<DateTime<Utc>>,
}

impl From<Result<(), ModelUnavailable>> for ModelAvailability {
    fn from(result: Result<(), ModelUnavailable>) -> Self {
        match result {
            Ok(()) => Self {
                available: true,
                reason: None,
                message: None,
                retry_at: None,
            },
            Err(e) => Self {
                available: false,
                reason: Some(e.reason),
                message: Some(e.message),
                retry_at: e.retry_at,
            },
        }
    }
}

pub fn canonical(model: &str) -> String {
    let (provider, rest) = ProviderRegistry::parse_model_id(model, "claude");
    format!("{provider}:{rest}")
}

fn base(model: &str) -> String {
    split_model_account(&canonical(model)).0.to_string()
}

/// A snapshot used for one selection. Final dispatch obtains a fresh snapshot.
pub struct AvailabilitySnapshot {
    pub settings: AvailabilitySettings,
    pub hidden_providers: HashSet<String>,
    pub models: Vec<String>,
    pub auth: HashMap<String, Option<bool>>,
    pub(crate) capabilities: HashMap<String, ModelRequirements>,
}

impl AvailabilitySnapshot {
    pub fn check(&self, registry: &ProviderRegistry, model: &str) -> Result<(), ModelUnavailable> {
        let model = canonical(model);
        let (provider, rest) = ProviderRegistry::parse_model_id(&model, "claude");
        let (_, account) = split_model_account(&rest);
        let fail = |reason, message: &str| ModelUnavailable {
            model: model.clone(),
            reason,
            message: message.into(),
            retry_at: None,
        };
        if self.hidden_providers.contains(&provider) {
            return Err(fail(
                UnavailableReason::HiddenProvider,
                "provider is hidden",
            ));
        }
        if self.settings.disabled_providers.contains(&provider) {
            return Err(fail(
                UnavailableReason::DisabledProvider,
                "provider is disabled",
            ));
        }
        if self
            .settings
            .hidden_models
            .iter()
            .any(|id| canonical(id) == model || canonical(id) == base(&model))
        {
            return Err(fail(UnavailableReason::HiddenModel, "model is hidden"));
        }
        if account.is_some_and(|a| {
            self.settings
                .disabled_accounts
                .contains(&format!("{provider}@{a}"))
        }) {
            return Err(fail(
                UnavailableReason::DisabledAccount,
                "account is disabled",
            ));
        }
        // Mock explicitly interprets @suffix as a scenario variant. Only
        // variants of an actually registered scenario are accepted.
        let model_base = base(&model);
        let mock_variant =
            provider == "mock" && !is_demo_model(&model_base) && self.models.contains(&model_base);
        if !self.models.contains(&model) && !mock_variant {
            return Err(fail(
                UnavailableReason::UnknownModel,
                "model is absent from the current provider catalog",
            ));
        }
        if self.auth.get(&provider) == Some(&Some(false)) {
            return Err(fail(
                UnavailableReason::AuthRequired,
                "provider needs an authenticated account",
            ));
        }
        if let Some(hold) = registry.rate_limits.hold_for(Some(&model), Utc::now()) {
            return Err(ModelUnavailable {
                model,
                reason: if super::rate_limits::is_capacity_failure(&hold.reason) {
                    UnavailableReason::Capacity
                } else {
                    UnavailableReason::RateLimit
                },
                message: hold.reason,
                retry_at: Some(hold.until),
            });
        }
        Ok(())
    }

    fn resolve_using(
        &self,
        registry: &ProviderRegistry,
        model: &str,
        policy: FailoverPolicy,
        compatible: impl Fn(&str) -> bool,
    ) -> Result<String, ModelUnavailable> {
        let model = canonical(model);
        let original = match self.check(registry, &model) {
            Ok(()) => return Ok(model),
            Err(e) => e,
        };
        if policy == FailoverPolicy::Disabled || is_demo_model(&model) {
            return Err(original);
        }
        let wanted = base(&model);
        let candidate =
            |id: &str| !is_demo_model(id) && compatible(id) && self.check(registry, id).is_ok();
        if let Some(id) = self
            .models
            .iter()
            .find(|id| base(id) == wanted && candidate(id))
        {
            return Ok(id.clone());
        }
        if !matches!(
            policy,
            FailoverPolicy::EquivalentProviders | FailoverPolicy::Review
        ) {
            return Err(original);
        }
        if let Some(group) = self
            .settings
            .equivalence_groups
            .iter()
            .find(|g| g.contains(&wanted))
        {
            for peer in group.iter().filter(|peer| **peer != wanted) {
                if let Some(id) = self
                    .models
                    .iter()
                    .find(|id| base(id) == *peer && candidate(id))
                {
                    return Ok(id.clone());
                }
            }
        }

        // Only settings explicitly assigned by a user establish equivalence.
        // Catalog tiers remain a provider-local ranking.
        let (provider, wanted_base) = ProviderRegistry::parse_model_id(&wanted, "claude");
        let assignments = registry.tier_assignments(&provider);
        if let Some((tier, _)) = super::tiers::TIER_LEVELS
            .into_iter()
            .rev()
            .find(|(tier, _)| assignments.models_in(*tier).contains(&wanted_base))
        {
            let mut provider_ids: Vec<_> = self.auth.keys().collect();
            provider_ids.sort();
            for provider in provider_ids {
                let assigned = registry.tier_assignments(provider);
                for peer in assigned.models_in(tier) {
                    let peer = format!("{provider}:{peer}");
                    if let Some(id) = self
                        .models
                        .iter()
                        .find(|id| base(id) == peer && candidate(id))
                    {
                        return Ok(id.clone());
                    }
                }
            }
        }
        Err(original)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModelRequirements {
    pub tools: bool,
    pub images: bool,
    pub reasoning: bool,
}

impl ModelRequirements {
    fn including(self, other: Self) -> Self {
        Self {
            tools: self.tools || other.tools,
            images: self.images || other.images,
            reasoning: self.reasoning || other.reasoning,
        }
    }

    fn supports(self, required: Self) -> bool {
        (!required.tools || self.tools)
            && (!required.images || self.images)
            && (!required.reasoning || self.reasoning)
    }
}

impl AvailabilitySnapshot {
    pub fn resolve(
        &self,
        registry: &ProviderRegistry,
        model: &str,
        policy: FailoverPolicy,
    ) -> Result<String, ModelUnavailable> {
        self.resolve_with_requirements(registry, model, policy, ModelRequirements::default())
    }

    pub(crate) fn resolve_with_requirements(
        &self,
        registry: &ProviderRegistry,
        model: &str,
        policy: FailoverPolicy,
        requirements: ModelRequirements,
    ) -> Result<String, ModelUnavailable> {
        let model = canonical(model);
        let wanted = base(&model);
        let (provider, _) = ProviderRegistry::parse_model_id(&model, "claude");
        let source = self.capabilities.get(&model).copied().or_else(|| {
            // A named model on these providers has the same capabilities
            // on every account. Independent servers can reuse model ids.
            if matches!(
                provider.as_str(),
                "claude" | "codex" | "grok" | "kimi" | "mock"
            ) {
                self.capabilities
                    .iter()
                    .filter(|(id, _)| base(id) == wanted)
                    .map(|(_, caps)| *caps)
                    .reduce(ModelRequirements::including)
            } else {
                None
            }
        });
        self.resolve_using(registry, &model, policy, |target| {
            source
                .zip(self.capabilities.get(target))
                .is_some_and(|(source, target)| target.supports(requirements.including(source)))
        })
    }
}

/// Proof token: bearer checked the model against current eligibility.
/// Constructed only by ProviderRegistry::eligible_model.
pub struct EligibleModel {
    model: String,
}
impl EligibleModel {
    pub fn into_model(self) -> String {
        self.model
    }
}

impl ProviderRegistry {
    pub async fn auto_model_candidates_for_db(
        &self,
        db: &Db,
    ) -> anyhow::Result<Vec<super::AutoCandidate>> {
        let snapshot = self.availability_snapshot(db).await?;
        let exclude = snapshot
            .hidden_providers
            .iter()
            .chain(snapshot.settings.disabled_providers.iter())
            .cloned()
            .collect();
        let mut candidates = self.auto_model_candidates(&exclude).await;
        for candidate in &mut candidates {
            candidate.models.retain(|m| {
                snapshot
                    .check(self, &format!("{}:{}", candidate.provider_id, m.id))
                    .is_ok()
            });
        }
        Ok(candidates)
    }

    pub async fn eligible_model(
        &self,
        db: &Db,
        model: &str,
    ) -> Result<EligibleModel, ModelUnavailable> {
        self.resolve_available_model(db, model, FailoverPolicy::Disabled)
            .await
            .map(|model| EligibleModel { model })
    }

    pub async fn availability_snapshot(&self, db: &Db) -> anyhow::Result<AvailabilitySnapshot> {
        self.availability_with_catalog(db)
            .await
            .map(|(snapshot, _)| snapshot)
    }

    /// Reuse the catalog built during strict eligibility checks for callers
    /// that also need display names or tiers.
    pub(crate) async fn availability_with_catalog(
        &self,
        db: &Db,
    ) -> anyhow::Result<(AvailabilitySnapshot, Vec<super::registry::ProviderInfo>)> {
        let settings = AvailabilitySettings::load(db).await?;
        let hidden_providers = crate::routes::settings::load_hidden_providers(db.clone()).await?;
        let exclude = hidden_providers
            .iter()
            .chain(settings.disabled_providers.iter())
            .cloned()
            .collect();
        let (available, excluded, demo_registered) = self.dispatch_catalog(&exclude).await;
        let mut models: Vec<_> = available
            .iter()
            .flat_map(|provider| {
                provider
                    .models
                    .iter()
                    .map(|m| format!("{}:{}", provider.id, m.id))
            })
            .collect();
        // The demo is an exact dispatch selector on both Mock modes. Keep
        // it out of the returned catalog and out of automatic replacement.
        if demo_registered {
            models.push(DEMO_MODEL_ID.to_string());
        }
        models.sort();
        let mut capabilities = HashMap::new();
        for provider in available.iter().chain(&excluded) {
            for model in &provider.models {
                if model.capabilities.is_empty() {
                    continue;
                }
                capabilities.insert(
                    format!("{}:{}", provider.id, model.id),
                    ModelRequirements {
                        tools: model.supports_tools()
                            || matches!(
                                provider.id.as_str(),
                                "claude" | "codex" | "cursor" | "gemini" | "grok" | "kimi"
                            ),
                        images: provider.capabilities.model_images_in(model) == Some(true),
                        reasoning: model.is_thinking(),
                    },
                );
            }
        }
        let snapshot = AvailabilitySnapshot {
            settings,
            hidden_providers,
            models,
            auth: self.provider_auth_status_except(&exclude).await,
            capabilities,
        };
        Ok((snapshot, available))
    }

    pub async fn resolve_available_model(
        &self,
        db: &Db,
        model: &str,
        policy: FailoverPolicy,
    ) -> Result<String, ModelUnavailable> {
        let snapshot = self
            .availability_snapshot(db)
            .await
            .map_err(|e| ModelUnavailable::settings_error(model, e))?;
        snapshot.resolve(self, model, policy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn eligibility_is_shared_and_reviews_only_use_explicit_peers() {
        let db = Db::in_memory().unwrap();
        let registry = ProviderRegistry::new();
        crate::provider::test_double::register_mock_provider(&registry).await;
        assert_eq!(
            registry
                .resolve_available_model(&db, "mock:echo", FailoverPolicy::Disabled)
                .await
                .unwrap(),
            "mock:echo"
        );
        assert_eq!(
            registry
                .resolve_available_model(&db, "mock:absent", FailoverPolicy::Review)
                .await
                .unwrap_err()
                .reason,
            UnavailableReason::UnknownModel
        );
        let mut settings = AvailabilitySettings {
            hidden_models: vec!["mock:echo".into()],
            ..Default::default()
        };
        settings.save(&db).await.unwrap();
        assert_eq!(
            registry
                .resolve_available_model(&db, "mock:echo", FailoverPolicy::Review)
                .await
                .unwrap_err()
                .reason,
            UnavailableReason::HiddenModel
        );
        // Equal or higher catalog tiers alone never authorize a substitute.
        settings.equivalence_groups = vec![vec!["mock:echo".into(), "mock:happy-path".into()]];
        settings.save(&db).await.unwrap();
        assert_eq!(
            registry
                .resolve_available_model(&db, "mock:echo", FailoverPolicy::Review)
                .await
                .unwrap(),
            "mock:happy-path"
        );
        assert!(
            registry
                .resolve_available_model(&db, "mock:echo", FailoverPolicy::SameProvider)
                .await
                .is_err()
        );
        registry
            .rate_limits
            .note(Some("mock:happy-path"), "quota exhausted", Utc::now());
        assert!(
            registry
                .resolve_available_model(&db, "mock:echo", FailoverPolicy::Review)
                .await
                .is_err()
        );
    }

    #[test]
    fn disabled_account_same_model_fallback_and_provider_rules() {
        let registry = ProviderRegistry::new();
        let mut snapshot = AvailabilitySnapshot {
            settings: AvailabilitySettings {
                disabled_accounts: vec!["codex@a".into()],
                ..Default::default()
            },
            hidden_providers: HashSet::new(),
            models: vec![
                "codex:model@a".into(),
                "codex:model@b".into(),
                "other:peer@a".into(),
            ],
            auth: HashMap::new(),
            capabilities: HashMap::new(),
        };
        assert_eq!(
            snapshot
                .resolve_using(&registry, "codex:model@a", FailoverPolicy::Review, |_| true)
                .unwrap(),
            "codex:model@b"
        );
        assert_eq!(
            snapshot
                .resolve_using(&registry, "codex:model@a", FailoverPolicy::Disabled, |_| {
                    true
                })
                .unwrap_err()
                .reason,
            UnavailableReason::DisabledAccount
        );
        snapshot.settings.disabled_providers.push("codex".into());
        assert_eq!(
            snapshot
                .check(&registry, "codex:model@b")
                .unwrap_err()
                .reason,
            UnavailableReason::DisabledProvider
        );
        snapshot
            .settings
            .equivalence_groups
            .push(vec!["codex:model".into(), "other:peer".into()]);
        assert_eq!(
            snapshot
                .resolve_using(&registry, "codex:model@a", FailoverPolicy::Review, |_| true)
                .unwrap(),
            "other:peer@a"
        );
        snapshot.hidden_providers.insert("other".into());
        assert!(
            snapshot
                .resolve_using(&registry, "codex:model@a", FailoverPolicy::Review, |_| true)
                .is_err()
        );
    }

    #[tokio::test]
    async fn malformed_hidden_provider_settings_fail_closed() {
        let db = Db::in_memory().unwrap();
        let registry = ProviderRegistry::new();
        crate::provider::test_double::register_mock_provider(&registry).await;
        db.plugin_store_put_blocking(
            crate::routes::settings::SETTINGS_NS,
            crate::routes::settings::SETTINGS_COLLECTION,
            "hidden_providers",
            r#"{"ids":["mock",7]}"#,
        )
        .unwrap();
        let error = registry
            .resolve_available_model(&db, "mock:echo", FailoverPolicy::Review)
            .await
            .unwrap_err();
        assert_eq!(error.reason, UnavailableReason::SettingsUnavailable);
    }

    #[test]
    fn replacement_preserves_capabilities_and_checks_explicit_groups_before_named_tiers() {
        use std::collections::BTreeMap;

        let registry = ProviderRegistry::new();
        for (provider, model) in [("source", "original"), ("tier", "peer")] {
            registry.set_tier_assignments(
                provider,
                super::super::tiers::TierAssignments::new(BTreeMap::from([(
                    3,
                    vec![model.into()],
                )]))
                .unwrap(),
            );
        }
        let required = ModelRequirements {
            tools: true,
            images: true,
            reasoning: true,
        };
        let mut snapshot = AvailabilitySnapshot {
            settings: AvailabilitySettings {
                hidden_models: vec!["source:original".into()],
                equivalence_groups: vec![vec![
                    "source:original".into(),
                    "group:tools-only".into(),
                    "group:unknown".into(),
                    "group:full".into(),
                ]],
                ..Default::default()
            },
            hidden_providers: HashSet::new(),
            models: [
                "group:tools-only",
                "group:unknown",
                "group:full",
                "tier:peer",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            auth: HashMap::from([("group".into(), Some(true)), ("tier".into(), Some(true))]),
            capabilities: HashMap::from([
                ("source:original".into(), required),
                (
                    "group:tools-only".into(),
                    ModelRequirements {
                        tools: true,
                        ..Default::default()
                    },
                ),
                ("group:full".into(), required),
                ("tier:peer".into(), required),
            ]),
        };
        let resolve = |snapshot: &AvailabilitySnapshot| {
            snapshot.resolve(&registry, "source:original", FailoverPolicy::Review)
        };
        assert_eq!(resolve(&snapshot).unwrap(), "group:full");
        snapshot.settings.hidden_models.push("group:full".into());
        assert_eq!(resolve(&snapshot).unwrap(), "tier:peer");
        snapshot.capabilities.remove("tier:peer");
        assert_eq!(
            resolve(&snapshot).unwrap_err().reason,
            UnavailableReason::HiddenModel
        );
    }
}
