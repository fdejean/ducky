//! Which models a provider offers, and which one a tier means.
//!
//! A tier ([`ModelTier`]) is what the user asks for — "frontier", "fast" — and
//! the catalog turns that into a concrete model id for a concrete provider. The
//! ids are suggestions that go stale as providers ship: `/model` accepts an id
//! the catalog has never heard of rather than refusing it.

use crate::ProviderId;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt, str::FromStr};

/// A provider-independent capability preference.
///
/// Tiers deliberately describe intent rather than a vendor product. Provider
/// model names change frequently, so the catalog translates this preference at
/// the edge of the application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum ModelTier {
    Frontier,
    #[default]
    Balanced,
    Fast,
}

impl ModelTier {
    pub const ALL: [Self; 3] = [Self::Frontier, Self::Balanced, Self::Fast];

    /// The canonical name: what the user types after `/tier`, and what `serde`
    /// writes. [`Display`](fmt::Display) title-cases it for the UI, but this is
    /// the spelling every parser and completion list is built from.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Frontier => "frontier",
            Self::Balanced => "balanced",
            Self::Fast => "fast",
        }
    }

    /// The next tier round, for the key that cycles them.
    ///
    /// In `ALL`'s order — frontier, balanced, fast — which reads as most to
    /// least, so the cycle goes one way down the ramp and wraps. Three values is
    /// short enough that wrapping is quicker than any pair of keys would be.
    pub fn next(self) -> Self {
        let index = Self::ALL
            .iter()
            .position(|tier| *tier == self)
            .unwrap_or_default();
        Self::ALL[(index + 1) % Self::ALL.len()]
    }
}

impl fmt::Display for ModelTier {
    /// Title-cased for display. Parse [`as_str`](ModelTier::as_str), not this.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Frontier => "Frontier",
            Self::Balanced => "Balanced",
            Self::Fast => "Fast",
        })
    }
}

impl FromStr for ModelTier {
    type Err = ParseModelTierError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim().to_ascii_lowercase();
        if let Some(tier) = Self::ALL.into_iter().find(|tier| tier.as_str() == value) {
            return Ok(tier);
        }
        // Synonyms for the canonical names, so `/tier max` and `/tier eco` work.
        match value.as_str() {
            "max" | "maximum" | "powerful" | "quality" => Ok(Self::Frontier),
            "balance" | "optimal" | "default" => Ok(Self::Balanced),
            "efficient" | "economy" | "eco" => Ok(Self::Fast),
            _ => Err(ParseModelTierError(value)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseModelTierError(String);

impl fmt::Display for ParseModelTierError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown model tier {:?}; expected frontier, balanced, or fast",
            self.0
        )
    }
}

impl std::error::Error for ParseModelTierError {}

/// How Ducky should choose the provider and model for a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum SelectionMode {
    /// Ducky chooses a provider, then maps the tier through that provider's
    /// catalog.
    Auto { tier: ModelTier },
    /// The provider is fixed, while the model is selected from a tier.
    Provider {
        provider: ProviderId,
        tier: ModelTier,
    },
    /// Both provider and provider-native model identifier are fixed.
    Model {
        provider: ProviderId,
        model_id: String,
    },
}

impl Default for SelectionMode {
    fn default() -> Self {
        Self::Auto {
            tier: ModelTier::Balanced,
        }
    }
}

impl SelectionMode {
    pub fn tier(&self) -> Option<ModelTier> {
        match self {
            Self::Auto { tier } | Self::Provider { tier, .. } => Some(*tier),
            Self::Model { .. } => None,
        }
    }

    pub fn provider(&self) -> Option<ProviderId> {
        match self {
            Self::Auto { .. } => None,
            Self::Provider { provider, .. } | Self::Model { provider, .. } => Some(*provider),
        }
    }
}

/// Describes how much confidence Ducky has in a built-in catalog entry.
///
/// Built-in identifiers are suggestions, not a promise that a particular
/// account or CLI version exposes that model. Provider discovery or user config
/// should replace them when available.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogConfidence {
    /// The running provider reported this model.
    Discovered,
    /// The user supplied the mapping in configuration.
    Configured,
    /// A replaceable built-in suggestion that must be verified at execution.
    Suggested,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSpec {
    pub provider: ProviderId,
    /// Identifier passed to the provider CLI.
    pub id: String,
    /// Stable, human-friendly label used before runtime metadata is available.
    pub display_name: String,
    pub tier: ModelTier,
    pub confidence: CatalogConfidence,
}

impl ModelSpec {
    pub fn configured(
        provider: ProviderId,
        id: impl Into<String>,
        display_name: impl Into<String>,
        tier: ModelTier,
    ) -> Self {
        Self {
            provider,
            id: id.into(),
            display_name: display_name.into(),
            tier,
            confidence: CatalogConfidence::Configured,
        }
    }
}

/// An owned catalog so discovered and configured entries can replace defaults
/// without changing routing code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCatalog {
    entries: BTreeMap<ProviderId, Vec<ModelSpec>>,
}

impl Default for ModelCatalog {
    fn default() -> Self {
        Self::suggested()
    }
}

impl ModelCatalog {
    pub fn empty() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    /// Provides useful initial choices for all built-in providers.
    ///
    /// Every entry is marked `Suggested`: model availability varies by CLI
    /// version, subscription, region, and provider rollout. These values are
    /// intentionally easy to override through `replace_provider` or `upsert`.
    pub fn suggested() -> Self {
        use ModelTier::{Balanced, Fast, Frontier};
        use ProviderId::{Claude, Codex, Cursor, Mistral, OpenCode};

        let mut catalog = Self::empty();
        for spec in [
            suggested(Claude, "opus", "Claude Opus", Frontier),
            suggested(Claude, "sonnet", "Claude Sonnet", Balanced),
            suggested(Claude, "haiku", "Claude Haiku", Fast),
            // Official Codex recommendations, verified against the installed
            // CLI's model/list on 2026-10-09. Suggestions do not grant access.
            suggested(Codex, "gpt-6-astra", "GPT-6 Astra", Frontier),
            suggested(Codex, "gpt-6.1-sol", "GPT-6.1 Sol", Balanced),
            suggested(Codex, "gpt-6-luna", "GPT-6 Luna", Fast),
            // Installed OpenCode 2.0.26 lists these provider-qualified IDs.
            // Suggestions remain distinct from verified account availability.
            suggested(OpenCode, "openai/gpt-6-astra", "GPT-6 Astra", Frontier),
            suggested(OpenCode, "openai/gpt-6.1-sol", "GPT-6.1 Sol", Balanced),
            suggested(OpenCode, "openai/gpt-6-luna", "GPT-6 Luna", Fast),
            // Cursor's installed account model list, checked 2026-10-09.
            suggested(
                Cursor,
                "claude-opus-5-5[context=300k,effort=medium,fast=false]",
                "Claude Opus 5.5",
                Frontier,
            ),
            suggested(Cursor, "composer-2.5", "Composer 2.5", Balanced),
            suggested(Cursor, "composer-2.5[fast=true]", "Composer 2.5 Fast", Fast),
            // Vibe resolves `VIBE_ACTIVE_MODEL` against the `alias` field of its
            // own `[[models]]` config, and rejects anything else outright with
            // "Active model not found in configuration". These are aliases, not
            // Mistral's API model names.
            suggested(
                Mistral,
                "mistral-medium-3.5",
                "Mistral Medium 3.5",
                Balanced,
            ),
            suggested(Mistral, "devstral-small", "Devstral Small", Fast),
        ] {
            catalog.upsert(spec);
        }
        catalog
    }

    pub fn entries(&self, provider: ProviderId) -> &[ModelSpec] {
        self.entries
            .get(&provider)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// Replaces suggestions with provider-discovered or user-configured data.
    pub fn replace_provider(&mut self, provider: ProviderId, mut entries: Vec<ModelSpec>) {
        for entry in &mut entries {
            entry.provider = provider;
        }
        self.entries.insert(provider, entries);
    }

    /// Inserts a model or replaces the same provider-native identifier.
    pub fn upsert(&mut self, spec: ModelSpec) {
        let entries = self.entries.entry(spec.provider).or_default();
        if let Some(existing) = entries
            .iter_mut()
            .find(|entry| entry.id.eq_ignore_ascii_case(&spec.id) && entry.tier == spec.tier)
        {
            *existing = spec;
        } else {
            entries.push(spec);
        }
    }

    pub fn resolve_tier(&self, provider: ProviderId, tier: ModelTier) -> Option<&ModelSpec> {
        let entries = self.entries(provider);
        entries.iter().find(|entry| entry.tier == tier).or_else(|| {
            (provider == ProviderId::Mistral && tier == ModelTier::Frontier)
                .then(|| {
                    entries
                        .iter()
                        .find(|entry| entry.tier == ModelTier::Balanced)
                })
                .flatten()
        })
    }

    pub fn resolve_direct(&self, provider: ProviderId, model_id: &str) -> Option<&ModelSpec> {
        self.entries(provider).iter().find(|entry| {
            entry.id.eq_ignore_ascii_case(model_id.trim())
                || entry.display_name.eq_ignore_ascii_case(model_id.trim())
        })
    }

    /// Resolves the model portion of a selection once routing has selected a
    /// provider. A direct selection must match that provider. Unknown direct
    /// IDs remain valid and are returned as runtime models rather than rejected;
    /// this permits newly released models before Ducky updates its catalog.
    pub fn resolve(
        &self,
        selection: &SelectionMode,
        routed_provider: ProviderId,
    ) -> Result<ResolvedModel, ResolveModelError> {
        match selection {
            SelectionMode::Auto { tier } => self.resolve_tier(routed_provider, *tier),
            SelectionMode::Provider { provider, tier } => {
                if *provider != routed_provider {
                    return Err(ResolveModelError::ProviderMismatch {
                        selected: *provider,
                        routed: routed_provider,
                    });
                }
                self.resolve_tier(*provider, *tier)
            }
            SelectionMode::Model { provider, model_id } => {
                if *provider != routed_provider {
                    return Err(ResolveModelError::ProviderMismatch {
                        selected: *provider,
                        routed: routed_provider,
                    });
                }
                return Ok(self.resolve_direct(*provider, model_id).map_or_else(
                    || ResolvedModel {
                        provider: *provider,
                        id: model_id.trim().to_owned(),
                        display_name: display_model_name(*provider, model_id),
                        tier: None,
                        confidence: None,
                    },
                    ResolvedModel::from,
                ));
            }
        }
        .map(ResolvedModel::from)
        .ok_or(ResolveModelError::TierUnavailable {
            provider: routed_provider,
            tier: selection.tier().unwrap_or_default(),
        })
    }
}

fn suggested(provider: ProviderId, id: &str, display_name: &str, tier: ModelTier) -> ModelSpec {
    ModelSpec {
        provider,
        id: id.to_owned(),
        display_name: display_name.to_owned(),
        tier,
        confidence: CatalogConfidence::Suggested,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedModel {
    pub provider: ProviderId,
    pub id: String,
    pub display_name: String,
    /// Unknown for an uncatalogued direct model.
    pub tier: Option<ModelTier>,
    /// `None` means Ducky accepted an uncatalogued user-provided identifier.
    pub confidence: Option<CatalogConfidence>,
}

impl From<&ModelSpec> for ResolvedModel {
    fn from(value: &ModelSpec) -> Self {
        Self {
            provider: value.provider,
            id: value.id.clone(),
            display_name: value.display_name.clone(),
            tier: Some(value.tier),
            confidence: Some(value.confidence),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveModelError {
    ProviderMismatch {
        selected: ProviderId,
        routed: ProviderId,
    },
    TierUnavailable {
        provider: ProviderId,
        tier: ModelTier,
    },
}

impl fmt::Display for ResolveModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProviderMismatch { selected, routed } => write!(
                f,
                "selection requires {selected}, but routing selected {routed}"
            ),
            Self::TierUnavailable { provider, tier } => {
                write!(f, "no {tier} model is configured for {provider}")
            }
        }
    }
}

impl std::error::Error for ResolveModelError {}

/// Converts a provider-native identifier into a compact human label. Runtime
/// metadata should call this function so the UI shows the actual model version
/// rather than only the requested tier.
pub fn display_model_name(provider: ProviderId, raw: &str) -> String {
    let raw = raw
        .trim()
        .strip_prefix("models/")
        .unwrap_or(raw.trim())
        .trim();
    if raw.is_empty() {
        return "Default model".to_owned();
    }

    match provider {
        ProviderId::Claude => claude_display_name(raw),
        ProviderId::Codex => codex_display_name(raw),
        ProviderId::Mistral => generic_display_name(raw),
        ProviderId::OpenCode | ProviderId::Cursor => generic_display_name(raw),
    }
}

fn claude_display_name(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    let family = ["fable", "opus", "sonnet", "haiku"]
        .into_iter()
        .find(|family| lower.split(['-', '_']).any(|part| part == *family));
    let Some(family) = family else {
        return generic_display_name(raw);
    };
    let parts = lower.split(['-', '_']).collect::<Vec<_>>();
    let family_index = parts.iter().position(|part| *part == family).unwrap_or(0);
    let version = parts
        .iter()
        .skip(family_index + 1)
        .filter(|part| part.chars().all(|ch| ch.is_ascii_digit()))
        .take(2)
        .copied()
        .collect::<Vec<_>>();
    let suffix = if version.is_empty() {
        String::new()
    } else {
        format!(" {}", version.join("."))
    };
    format!("Claude {}{suffix}", title_word(family))
}

fn codex_display_name(raw: &str) -> String {
    let mut name = generic_display_name(raw);
    if name.to_ascii_lowercase().starts_with("gpt ") {
        name.replace_range(..3, "GPT");
    }
    name
}

fn generic_display_name(raw: &str) -> String {
    raw.split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            if part.eq_ignore_ascii_case("gpt") {
                "GPT".to_owned()
            } else if part.chars().all(|ch| ch.is_ascii_digit() || ch == '.') {
                part.to_owned()
            } else {
                title_word(part)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn title_word(value: &str) -> String {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    first
        .to_uppercase()
        .chain(chars.flat_map(char::to_lowercase))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tiers_and_sensible_aliases() {
        assert_eq!("frontier".parse(), Ok(ModelTier::Frontier));
        assert_eq!("max".parse(), Ok(ModelTier::Frontier));
        assert_eq!("optimal".parse(), Ok(ModelTier::Balanced));
        assert_eq!("default".parse(), Ok(ModelTier::Balanced));
        assert_eq!("fast".parse(), Ok(ModelTier::Fast));
        assert_eq!("efficient".parse(), Ok(ModelTier::Fast));
        assert!("expensive".parse::<ModelTier>().is_err());
    }

    /// The `/tier` completion offers `as_str`, so `as_str` must parse back.
    #[test]
    fn every_tier_round_trips_through_its_canonical_name() {
        for tier in ModelTier::ALL {
            assert_eq!(tier.as_str().parse(), Ok(tier));
        }
    }

    #[test]
    fn defaults_to_auto_balanced() {
        assert_eq!(
            SelectionMode::default(),
            SelectionMode::Auto {
                tier: ModelTier::Balanced
            }
        );
    }

    #[test]
    fn suggested_catalog_has_every_tier_for_every_provider() {
        let catalog = ModelCatalog::default();
        for provider in ProviderId::ALL {
            for tier in ModelTier::ALL {
                let model = catalog.resolve_tier(provider, tier).unwrap();
                assert_eq!(model.provider, provider);
                assert_eq!(model.confidence, CatalogConfidence::Suggested);
            }
        }
    }

    #[test]
    fn provider_tier_resolves_to_owned_runtime_model() {
        let catalog = ModelCatalog::default();
        let resolved = catalog
            .resolve(
                &SelectionMode::Provider {
                    provider: ProviderId::Claude,
                    tier: ModelTier::Frontier,
                },
                ProviderId::Claude,
            )
            .unwrap();
        assert_eq!(resolved.id, "opus");
        assert_eq!(resolved.tier, Some(ModelTier::Frontier));
    }

    #[test]
    fn codex_tiers_use_current_official_model_recommendations() {
        let catalog = ModelCatalog::default();
        for (tier, id) in [
            (ModelTier::Frontier, "gpt-6-astra"),
            (ModelTier::Balanced, "gpt-6.1-sol"),
            (ModelTier::Fast, "gpt-6-luna"),
        ] {
            let model = catalog.resolve_tier(ProviderId::Codex, tier).unwrap();
            assert_eq!(model.id, id);
            assert_eq!(model.confidence, CatalogConfidence::Suggested);
        }
    }

    #[test]
    fn direct_selection_accepts_future_uncatalogued_models() {
        let catalog = ModelCatalog::default();
        let resolved = catalog
            .resolve(
                &SelectionMode::Model {
                    provider: ProviderId::Claude,
                    model_id: "claude-opus-4-8".into(),
                },
                ProviderId::Claude,
            )
            .unwrap();
        assert_eq!(resolved.display_name, "Claude Opus 4.8");
        assert_eq!(resolved.confidence, None);
    }

    #[test]
    fn rejects_selection_and_route_provider_mismatch() {
        let error = ModelCatalog::default()
            .resolve(
                &SelectionMode::Provider {
                    provider: ProviderId::Claude,
                    tier: ModelTier::Balanced,
                },
                ProviderId::Mistral,
            )
            .unwrap_err();
        assert!(matches!(error, ResolveModelError::ProviderMismatch { .. }));
    }

    #[test]
    fn configured_provider_entries_replace_suggestions() {
        let mut catalog = ModelCatalog::default();
        catalog.replace_provider(
            ProviderId::Mistral,
            vec![ModelSpec::configured(
                ProviderId::Claude,
                "company-model",
                "Company Model",
                ModelTier::Balanced,
            )],
        );
        assert_eq!(catalog.entries(ProviderId::Mistral).len(), 1);
        assert_eq!(
            catalog.entries(ProviderId::Mistral)[0].provider,
            ProviderId::Mistral
        );
        assert_eq!(
            catalog
                .resolve_tier(ProviderId::Mistral, ModelTier::Frontier)
                .map(|model| model.id.as_str()),
            Some("company-model")
        );
    }

    #[test]
    fn upsert_replaces_identifier_case_insensitively() {
        let mut catalog = ModelCatalog::empty();
        catalog.upsert(ModelSpec::configured(
            ProviderId::Codex,
            "MODEL-X",
            "Old",
            ModelTier::Frontier,
        ));
        catalog.upsert(ModelSpec::configured(
            ProviderId::Codex,
            "model-x",
            "New",
            ModelTier::Frontier,
        ));
        assert_eq!(catalog.entries(ProviderId::Codex).len(), 1);
        assert_eq!(catalog.entries(ProviderId::Codex)[0].display_name, "New");
    }

    #[test]
    fn normalizes_actual_claude_model_version() {
        assert_eq!(
            display_model_name(ProviderId::Claude, "claude-fable-5-1"),
            "Claude Fable 5.1"
        );
        assert_eq!(
            display_model_name(ProviderId::Claude, "claude-opus-5-5"),
            "Claude Opus 5.5"
        );
        assert_eq!(
            display_model_name(ProviderId::Claude, "claude-opus-4-8"),
            "Claude Opus 4.8"
        );
        assert_eq!(
            display_model_name(ProviderId::Claude, "claude-sonnet-4-6"),
            "Claude Sonnet 4.6"
        );
        assert_eq!(
            display_model_name(ProviderId::Claude, "haiku"),
            "Claude Haiku"
        );
    }

    #[test]
    fn normalizes_other_provider_model_names() {
        assert_eq!(
            display_model_name(ProviderId::Codex, "gpt-6.1-sol"),
            "GPT 6.1 Sol"
        );
        assert_eq!(
            display_model_name(ProviderId::Codex, "gpt-5.3-codex"),
            "GPT 5.3 Codex"
        );
        assert_eq!(
            display_model_name(ProviderId::Mistral, "devstral-small-2"),
            "Devstral Small 2"
        );
        assert_eq!(display_model_name(ProviderId::Mistral, ""), "Default model");
    }
    #[test]
    fn mistral_frontier_reuses_balanced_but_fast_stays_distinct() {
        let catalog = ModelCatalog::default();
        let frontier = catalog
            .resolve_tier(ProviderId::Mistral, ModelTier::Frontier)
            .unwrap();
        let balanced = catalog
            .resolve_tier(ProviderId::Mistral, ModelTier::Balanced)
            .unwrap();
        let fast = catalog
            .resolve_tier(ProviderId::Mistral, ModelTier::Fast)
            .unwrap();
        assert_eq!(frontier.id, balanced.id);
        assert_ne!(frontier.id, fast.id);
    }
}
