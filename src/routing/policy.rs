//! User-defined policy for choosing a provider from quota and model data.
//!
//! Task classification lives in [`crate::router`]; this module owns the other
//! half of the decision: given the providers that are up, how much of their
//! subscription window is already spent, and which models they can actually
//! serve for the requested tier, which one should Ducky use?
//!
//! Quota data stays honest here. A provider with no reported percentage is
//! never scored as if it were empty or full without the user saying which
//! assumption they want; see [`UnknownQuota`].
use crate::{
    config::ProviderConfig,
    provider::catalog::{ModelCatalog, ModelTier},
    provider::{ProviderId, ProviderStatus},
    routing::TaskKind,
    usage::quota::{ProviderMetadata, QuotaSource, QuotaWindow},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Points awarded to a provider whose configured strengths match the task.
const STRENGTH_MATCH: i32 = 20;
/// Points awarded per rank in `prefer`, most preferred first.
const PREFERENCE_STEP: i32 = 5;
/// A nudge for a provider Ducky ships an opinion about, on top of whatever the
/// config says. Deliberately far smaller than [`STRENGTH_MATCH`] and
/// [`PREFERENCE_STEP`]: it exists only to break a tie between two providers that
/// both claim the task, and must never outrank what the user actually wrote.
const NATIVE_AFFINITY: i32 = 4;
/// Every enabled provider starts here, so a provider with no configured
/// strengths is still eligible to lead.
const BASE_SCORE: i32 = 10;

/// The task affinities Ducky ships with, used only as a tiebreak — see
/// [`NATIVE_AFFINITY`]. This is a default opinion, not policy: a user who wants
/// a different lead sets `routing.provider_policy.prefer`, which outscores it.
const NATIVE_AFFINITIES: [(ProviderId, &[TaskKind]); 2] = [
    (ProviderId::Codex, &[TaskKind::Implementation]),
    (
        ProviderId::Gemini,
        &[TaskKind::Research, TaskKind::Multimodal],
    ),
];

/// How the policy trades capability against remaining quota.
///
/// Three of these are the headline choices a user reaches for, phrased the way
/// they think about spreading their subscriptions:
///
/// - [`Capability`](Self::Capability) — *focus on one, then switch when it is
///   full.* Keep leading with the best-matching provider and only move off it
///   once it crosses the limit.
/// - [`PreserveQuota`](Self::PreserveQuota) — *always spend the least-used one.*
///   Spread the load so no single subscription drains first.
/// - [`SpendClosestToReset`](Self::SpendClosestToReset) — *focus on whichever
///   provider resets soonest.* Burn down the window that is about to refill
///   anyway, so its remaining quota is not left on the table.
///
/// [`QuotaAware`](Self::QuotaAware) is the middle ground between the first two,
/// weighing task fit and headroom together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RoutingStrategy {
    /// Pick the best-matching provider. Quota only excludes a provider that is
    /// over the configured limit. "Focus on one, then switch when it is full."
    #[default]
    Capability,
    /// Weigh task fit and remaining quota together.
    QuotaAware,
    /// Spend from the provider with the most headroom, and use task fit only to
    /// break ties. "Always spend the least-used one."
    PreserveQuota,
    /// Favour the provider whose quota window resets soonest, using task fit
    /// only to break ties. "Focus on whichever resets first."
    SpendClosestToReset,
}

impl RoutingStrategy {
    pub const ALL: [Self; 4] = [
        Self::Capability,
        Self::QuotaAware,
        Self::PreserveQuota,
        Self::SpendClosestToReset,
    ];

    /// Score awarded to a provider with a completely unused quota window, or —
    /// for [`SpendClosestToReset`](Self::SpendClosestToReset) — one that resets
    /// immediately. This is how heavily the quota half of the score outweighs
    /// task fit.
    fn default_quota_weight(self) -> i32 {
        match self {
            Self::Capability => 0,
            Self::QuotaAware => 30,
            Self::PreserveQuota | Self::SpendClosestToReset => 120,
        }
    }
}

impl std::fmt::Display for RoutingStrategy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Capability => "capability",
            Self::QuotaAware => "quota-aware",
            Self::PreserveQuota => "preserve-quota",
            Self::SpendClosestToReset => "closest-reset",
        })
    }
}

impl std::str::FromStr for RoutingStrategy {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> anyhow::Result<Self> {
        match value.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            // The right-hand aliases are the plain-language names the three
            // headline intents are offered under; keep them in sync with the
            // `/routing` help text.
            "capability" | "strength" | "best" | "focus-one" | "focus" | "sticky" | "single" => {
                Ok(Self::Capability)
            }
            "quota-aware" | "quota" | "balanced" => Ok(Self::QuotaAware),
            "preserve-quota" | "preserve" | "conserve" | "always-least" | "least" | "spread" => {
                Ok(Self::PreserveQuota)
            }
            // Not `reset`: that word already restores the default policy in
            // `/routing`, so it must not also name a strategy.
            "closest-reset" | "closest" | "burn-down" | "burndown" => Ok(Self::SpendClosestToReset),
            other => Err(anyhow::anyhow!(
                "unknown routing strategy {other:?}; expected capability, quota-aware, preserve-quota, or closest-reset"
            )),
        }
    }
}

/// What to do with a provider that reports no usable quota percentage.
///
/// The default is deliberately cautious: several CLIs never expose an account
/// percentage, and treating "no data" as "plenty left" would hand every
/// quota-driven decision to exactly those providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnknownQuota {
    /// Rank it as if its quota were untouched.
    Optimistic,
    /// Rank it below any provider with known headroom.
    #[default]
    Cautious,
    /// Skip it whenever another provider reports usable quota.
    Avoid,
}

impl std::fmt::Display for UnknownQuota {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Optimistic => "optimistic",
            Self::Cautious => "cautious",
            Self::Avoid => "avoid",
        })
    }
}

impl std::str::FromStr for UnknownQuota {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> anyhow::Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "optimistic" => Ok(Self::Optimistic),
            "cautious" => Ok(Self::Cautious),
            "avoid" => Ok(Self::Avoid),
            other => Err(anyhow::anyhow!(
                "unknown quota assumption {other:?}; expected optimistic, cautious, or avoid"
            )),
        }
    }
}

/// The user-defined provider-selection policy, persisted under
/// `[routing.provider_policy]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderPolicy {
    pub strategy: RoutingStrategy,
    /// Exclude a provider once its reported usage reaches this percentage.
    pub max_quota_used_percent: Option<f64>,
    /// Keep routing when every provider is over `max_quota_used_percent`, using
    /// the least-used one instead of failing the request.
    pub allow_over_limit_fallback: bool,
    /// Overrides the weight the strategy gives to remaining quota.
    pub quota_weight: Option<i32>,
    pub unknown_quota: UnknownQuota,
    /// Providers to favour, most preferred first.
    pub prefer: Vec<ProviderId>,
    /// Never route to these providers automatically. An explicit
    /// `/provider` or `/model` lock still wins.
    pub avoid: Vec<ProviderId>,
    /// Exclude a provider with no catalog model for the requested tier.
    pub require_tier_model: bool,
    /// Restricts which providers may serve a tier, e.g.
    /// `frontier = ["claude", "codex"]`. Kept last: TOML requires a struct's
    /// plain values to be emitted before any nested table.
    pub tier_providers: BTreeMap<ModelTier, Vec<ProviderId>>,
}

impl Default for ProviderPolicy {
    fn default() -> Self {
        Self {
            strategy: RoutingStrategy::default(),
            max_quota_used_percent: Some(95.0),
            allow_over_limit_fallback: true,
            quota_weight: None,
            unknown_quota: UnknownQuota::default(),
            prefer: Vec::new(),
            avoid: Vec::new(),
            require_tier_model: true,
            tier_providers: BTreeMap::new(),
        }
    }
}

impl ProviderPolicy {
    fn quota_weight(&self) -> i32 {
        self.quota_weight
            .unwrap_or_else(|| self.strategy.default_quota_weight())
    }

    /// A one-line description for the config panel and `/routing`.
    pub fn summary(&self) -> String {
        let limit = self
            .max_quota_used_percent
            .map_or_else(|| "no limit".into(), |limit| format!("limit {limit:.0}%"));
        let prefer = if self.prefer.is_empty() {
            String::new()
        } else {
            format!(
                " · prefer {}",
                self.prefer
                    .iter()
                    .map(ProviderId::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        format!(
            "{} · {limit} · unknown quota {}{prefer}",
            self.strategy, self.unknown_quota
        )
    }
}

/// Account-level quota usage per provider, as most recently reported.
///
/// Only provider-reported account windows are recorded. A session-context
/// metric such as Vibe's is not subscription quota and must not steer routing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QuotaSnapshot {
    used_percent: BTreeMap<ProviderId, f64>,
    /// When each provider's quota window next refills, as a Unix timestamp. The
    /// soonest account window is kept, since that is the one whose refill the
    /// [`SpendClosestToReset`](RoutingStrategy::SpendClosestToReset) strategy
    /// races to spend.
    resets_at: BTreeMap<ProviderId, i64>,
}

impl QuotaSnapshot {
    pub fn from_metadata(metadata: &BTreeMap<ProviderId, ProviderMetadata>) -> Self {
        let mut snapshot = Self::default();
        for (provider, entry) in metadata {
            let account = || entry.quota_windows.iter().filter(|w| is_account_window(w));
            if let Some(worst) = account()
                .filter_map(|window| window.used_percent)
                .fold(None, |worst: Option<f64>, used| {
                    Some(worst.map_or(used, |worst| worst.max(used)))
                })
            {
                snapshot.record(*provider, worst);
            }
            if let Some(soonest) = account().filter_map(|window| window.resets_at).min() {
                snapshot.record_reset(*provider, soonest);
            }
        }
        snapshot
    }

    /// Records a percentage, ignoring values outside `0..=100`.
    pub fn record(&mut self, provider: ProviderId, used_percent: f64) {
        if used_percent.is_finite() && (0.0..=100.0).contains(&used_percent) {
            self.used_percent.insert(provider, used_percent);
        }
    }

    /// Records when a provider's quota next resets, ignoring non-positive
    /// timestamps.
    pub fn record_reset(&mut self, provider: ProviderId, resets_at: i64) {
        if resets_at > 0 {
            self.resets_at.insert(provider, resets_at);
        }
    }

    pub fn used_percent(&self, provider: ProviderId) -> Option<f64> {
        self.used_percent.get(&provider).copied()
    }

    pub fn resets_at(&self, provider: ProviderId) -> Option<i64> {
        self.resets_at.get(&provider).copied()
    }

    pub fn headroom_percent(&self, provider: ProviderId) -> Option<f64> {
        self.used_percent(provider).map(|used| 100.0 - used)
    }

    pub fn is_empty(&self) -> bool {
        self.used_percent.is_empty() && self.resets_at.is_empty()
    }
}

/// A quota window that describes the subscription account rather than the
/// context of one session.
fn is_account_window(window: &QuotaWindow) -> bool {
    window.source == QuotaSource::ProviderReported
        && !window.label.eq_ignore_ascii_case("session context")
}

/// Everything the policy needs about one routing request.
pub struct PolicyInput<'a> {
    pub task: TaskKind,
    /// `None` when the user locked an exact model, so no tier applies.
    pub tier: Option<ModelTier>,
    pub statuses: &'a BTreeMap<ProviderId, ProviderStatus>,
    pub providers: &'a BTreeMap<ProviderId, ProviderConfig>,
    pub catalog: &'a ModelCatalog,
    pub quota: &'a QuotaSnapshot,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderScore {
    pub provider: ProviderId,
    pub score: i32,
    pub quota_used_percent: Option<f64>,
    /// Set when the policy took the provider out of the running.
    pub excluded: Option<String>,
    /// Why quota affected this score, when it did.
    pub quota_note: Option<String>,
}

impl ProviderScore {
    pub fn eligible(&self) -> bool {
        self.excluded.is_none()
    }
}

/// Ranks every provider under the policy, best first, with excluded providers
/// last so the UI can explain why a provider was passed over.
pub fn rank(policy: &ProviderPolicy, input: &PolicyInput<'_>) -> Vec<ProviderScore> {
    rank_at(policy, input, Utc::now())
}

/// [`rank`] with the clock injected, so the reset-time strategy is testable.
pub fn rank_at(
    policy: &ProviderPolicy,
    input: &PolicyInput<'_>,
    now: DateTime<Utc>,
) -> Vec<ProviderScore> {
    let known_headroom_exists = input
        .statuses
        .values()
        .filter(|status| status.available())
        .any(|status| input.quota.used_percent(status.id).is_some());
    let mut scores: Vec<ProviderScore> = input
        .statuses
        .values()
        .filter(|status| status.available())
        .map(|status| score_provider(policy, input, status.id, known_headroom_exists, now))
        .collect();

    if policy.allow_over_limit_fallback
        && !scores.iter().any(ProviderScore::eligible)
        && let Some(best) = least_used_over_limit(&mut scores)
    {
        best.excluded = None;
        best.quota_note = Some(format!(
            "every provider is over the {}% limit; using the least-used one",
            policy
                .max_quota_used_percent
                .map(|limit| format!("{limit:.0}"))
                .unwrap_or_default()
        ));
    }

    scores.sort_by(|a, b| {
        b.eligible()
            .cmp(&a.eligible())
            .then(b.score.cmp(&a.score))
            .then(a.provider.cmp(&b.provider))
    });
    scores
}

/// The best candidate under the policy, if any provider survives it.
pub fn select(policy: &ProviderPolicy, input: &PolicyInput<'_>) -> Option<ProviderScore> {
    rank(policy, input)
        .into_iter()
        .find(ProviderScore::eligible)
}

fn least_used_over_limit(scores: &mut [ProviderScore]) -> Option<&mut ProviderScore> {
    scores
        .iter_mut()
        .filter(|score| score.quota_used_percent.is_some())
        .min_by(|a, b| {
            a.quota_used_percent
                .unwrap_or(100.0)
                .total_cmp(&b.quota_used_percent.unwrap_or(100.0))
        })
}

fn score_provider(
    policy: &ProviderPolicy,
    input: &PolicyInput<'_>,
    provider: ProviderId,
    known_headroom_exists: bool,
    now: DateTime<Utc>,
) -> ProviderScore {
    let used = input.quota.used_percent(provider);
    let mut score = ProviderScore {
        provider,
        score: 0,
        quota_used_percent: used,
        excluded: None,
        quota_note: None,
    };
    if let Some(reason) = excluded_by(policy, input, provider, known_headroom_exists) {
        score.excluded = Some(reason);
        return score;
    }

    let mut points = BASE_SCORE + capability_points(input, provider);
    if let Some(rank) = policy.prefer.iter().position(|id| *id == provider) {
        let ranks = i32::try_from(policy.prefer.len()).unwrap_or(i32::MAX);
        points += (ranks - i32::try_from(rank).unwrap_or(0)) * PREFERENCE_STEP;
    }

    let weight = policy.quota_weight();
    if weight != 0 {
        let (fraction, note) = quota_fraction(policy, input, provider, used, now);
        points += (fraction * f64::from(weight)).round() as i32;
        score.quota_note = note;
    }
    score.score = points;
    score
}

/// The quota half of the score, as a `0.0..=1.0` fraction of the strategy's
/// weight plus a note explaining it. Every strategy but
/// [`SpendClosestToReset`](RoutingStrategy::SpendClosestToReset) scores on
/// remaining headroom; that one scores on how soon the window refills.
fn quota_fraction(
    policy: &ProviderPolicy,
    input: &PolicyInput<'_>,
    provider: ProviderId,
    used: Option<f64>,
    now: DateTime<Utc>,
) -> (f64, Option<String>) {
    if policy.strategy == RoutingStrategy::SpendClosestToReset {
        return match input.quota.resets_at(provider) {
            Some(resets_at) => {
                let seconds = resets_at - now.timestamp();
                (
                    reset_closeness(seconds),
                    Some(format!("quota resets in {}", human_reset(seconds))),
                )
            }
            // No reset time is treated like unknown quota: assumed imminent
            // only when the user has opted into optimism, otherwise ranked last.
            None if policy.unknown_quota == UnknownQuota::Optimistic => {
                (1.0, Some("reset time unknown; assumed imminent".into()))
            }
            None => (0.0, Some("reset time unknown; ranked last".into())),
        };
    }
    match (used, policy.unknown_quota) {
        (Some(used), _) => (
            (100.0 - used) / 100.0,
            Some(format!("{used:.0}% of quota used")),
        ),
        (None, UnknownQuota::Optimistic) => (1.0, Some("quota unknown; assumed available".into())),
        // Cautious and Avoid both rank an unknown provider below one with
        // measured headroom; Avoid additionally excludes it above.
        (None, _) => (0.0, Some("quota unknown; ranked last".into())),
    }
}

/// Turns seconds-until-reset into a `0.0..=1.0` closeness, so a window that
/// refills sooner scores higher. A window already past due counts as resetting
/// now. The curve is `1 / (1 + hours)`: 1.0 at reset, 0.5 an hour out, ~0.17
/// five hours out.
fn reset_closeness(seconds_until_reset: i64) -> f64 {
    let hours = seconds_until_reset.max(0) as f64 / 3600.0;
    1.0 / (1.0 + hours)
}

/// A compact "1h05m" / "42m" rendering of a reset horizon for routing notes.
fn human_reset(seconds_until_reset: i64) -> String {
    let minutes = seconds_until_reset.max(0) / 60;
    if minutes < 60 {
        format!("{minutes}m")
    } else {
        format!("{}h{:02}m", minutes / 60, minutes % 60)
    }
}

fn excluded_by(
    policy: &ProviderPolicy,
    input: &PolicyInput<'_>,
    provider: ProviderId,
    known_headroom_exists: bool,
) -> Option<String> {
    if policy.avoid.contains(&provider) {
        return Some("excluded by policy".into());
    }
    if let Some(tier) = input.tier {
        if let Some(allowed) = policy.tier_providers.get(&tier)
            && !allowed.contains(&provider)
        {
            return Some(format!("not allowed for the {tier} tier"));
        }
        if policy.require_tier_model && input.catalog.resolve_tier(provider, tier).is_none() {
            return Some(format!("no {tier} model in the catalog"));
        }
    }
    match input.quota.used_percent(provider) {
        Some(used) => policy
            .max_quota_used_percent
            .filter(|limit| used >= *limit)
            .map(|limit| format!("{used:.0}% of quota used, at or above the {limit:.0}% limit")),
        None => (policy.unknown_quota == UnknownQuota::Avoid && known_headroom_exists)
            .then(|| "quota unknown and other providers report theirs".into()),
    }
}

/// Task fit: what the config claims the provider is good at, plus the small
/// built-in tiebreak in [`NATIVE_AFFINITIES`]. The configured strength is worth
/// five times the affinity, so editing `strengths` always beats Ducky's opinion.
fn capability_points(input: &PolicyInput<'_>, provider: ProviderId) -> i32 {
    let mut points = 0;
    if let Some(config) = input.providers.get(&provider)
        && config
            .strengths
            .iter()
            .any(|strength| strength == input.task.strength())
    {
        points += STRENGTH_MATCH;
    }
    if NATIVE_AFFINITIES
        .iter()
        .any(|(native, tasks)| *native == provider && tasks.contains(&input.task))
    {
        points += NATIVE_AFFINITY;
    }
    points
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, provider::QuotaKnowledge};

    fn statuses() -> BTreeMap<ProviderId, ProviderStatus> {
        ProviderId::ALL
            .into_iter()
            .map(|id| {
                (
                    id,
                    ProviderStatus {
                        id,
                        enabled: true,
                        installed: true,
                        version: None,
                        quota: QuotaKnowledge::Unknown,
                        cooldown_until: None,
                        last_error: None,
                    },
                )
            })
            .collect()
    }

    struct Fixture {
        config: Config,
        catalog: ModelCatalog,
        statuses: BTreeMap<ProviderId, ProviderStatus>,
        quota: QuotaSnapshot,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                config: Config::default(),
                catalog: ModelCatalog::default(),
                statuses: statuses(),
                quota: QuotaSnapshot::default(),
            }
        }

        fn input(&self, task: TaskKind, tier: ModelTier) -> PolicyInput<'_> {
            PolicyInput {
                task,
                tier: Some(tier),
                statuses: &self.statuses,
                providers: &self.config.providers,
                catalog: &self.catalog,
                quota: &self.quota,
            }
        }
    }

    #[test]
    fn capability_strategy_ignores_headroom() {
        let mut fixture = Fixture::new();
        fixture.quota.record(ProviderId::Codex, 80.0);
        fixture.quota.record(ProviderId::Gemini, 1.0);
        let policy = ProviderPolicy::default();
        let selected = select(
            &policy,
            &fixture.input(TaskKind::Implementation, ModelTier::Balanced),
        )
        .unwrap();
        assert_eq!(selected.provider, ProviderId::Codex);
    }

    #[test]
    fn preserve_quota_prefers_the_provider_with_headroom() {
        let mut fixture = Fixture::new();
        fixture.quota.record(ProviderId::Codex, 80.0);
        fixture.quota.record(ProviderId::Gemini, 1.0);
        let policy = ProviderPolicy {
            strategy: RoutingStrategy::PreserveQuota,
            ..ProviderPolicy::default()
        };
        let selected = select(
            &policy,
            &fixture.input(TaskKind::Implementation, ModelTier::Balanced),
        )
        .unwrap();
        assert_eq!(selected.provider, ProviderId::Gemini);
        assert_eq!(selected.quota_used_percent, Some(1.0));
    }

    #[test]
    fn closest_reset_leads_with_the_soonest_refill() {
        use chrono::{Duration, Utc};
        let now = Utc::now();
        let mut fixture = Fixture::new();
        // Equal headroom, so only the reset horizon can decide.
        fixture.quota.record(ProviderId::Codex, 40.0);
        fixture.quota.record(ProviderId::Gemini, 40.0);
        fixture
            .quota
            .record_reset(ProviderId::Codex, (now + Duration::hours(4)).timestamp());
        fixture.quota.record_reset(
            ProviderId::Gemini,
            (now + Duration::minutes(20)).timestamp(),
        );
        let policy = ProviderPolicy {
            strategy: RoutingStrategy::SpendClosestToReset,
            ..ProviderPolicy::default()
        };
        let ranked = rank_at(
            &policy,
            &fixture.input(TaskKind::Implementation, ModelTier::Balanced),
            now,
        );
        let lead = ranked.iter().find(|score| score.eligible()).unwrap();
        assert_eq!(
            lead.provider,
            ProviderId::Gemini,
            "the window resetting in 20m should be spent before the one 4h out"
        );
        assert!(lead.quota_note.as_ref().unwrap().contains("resets in 20m"));
    }

    /// With no reset timestamp the cautious default ranks a provider below any
    /// whose refill is known, rather than guessing its window is about to turn.
    #[test]
    fn closest_reset_ranks_an_unknown_refill_last() {
        use chrono::{Duration, Utc};
        let now = Utc::now();
        let mut fixture = Fixture::new();
        fixture
            .quota
            .record_reset(ProviderId::Gemini, (now + Duration::hours(3)).timestamp());
        let policy = ProviderPolicy {
            strategy: RoutingStrategy::SpendClosestToReset,
            ..ProviderPolicy::default()
        };
        let ranked = rank_at(
            &policy,
            &fixture.input(TaskKind::Implementation, ModelTier::Balanced),
            now,
        );
        let lead = ranked.iter().find(|score| score.eligible()).unwrap();
        assert_eq!(
            lead.provider,
            ProviderId::Gemini,
            "the only provider with a known reset should lead over the unknowns"
        );
    }

    #[test]
    fn the_snapshot_keeps_the_soonest_account_reset() {
        let metadata = [(
            ProviderId::Codex,
            ProviderMetadata {
                model: None,
                quota_windows: vec![
                    QuotaWindow {
                        label: "primary".into(),
                        used_percent: Some(20.0),
                        window_minutes: None,
                        resets_at: Some(2_000),
                        source: QuotaSource::ProviderReported,
                    },
                    QuotaWindow {
                        label: "secondary".into(),
                        used_percent: Some(20.0),
                        window_minutes: None,
                        resets_at: Some(1_000),
                        source: QuotaSource::ProviderReported,
                    },
                ],
            },
        )]
        .into_iter()
        .collect();
        let snapshot = QuotaSnapshot::from_metadata(&metadata);
        assert_eq!(snapshot.resets_at(ProviderId::Codex), Some(1_000));
    }

    #[test]
    fn a_provider_over_the_limit_is_excluded() {
        let mut fixture = Fixture::new();
        fixture.quota.record(ProviderId::Codex, 96.0);
        let policy = ProviderPolicy::default();
        let ranked = rank(
            &policy,
            &fixture.input(TaskKind::Implementation, ModelTier::Balanced),
        );
        let codex = ranked
            .iter()
            .find(|score| score.provider == ProviderId::Codex)
            .unwrap();
        assert!(!codex.eligible());
        assert!(codex.excluded.as_ref().unwrap().contains("95% limit"));
        assert_ne!(
            select(
                &policy,
                &fixture.input(TaskKind::Implementation, ModelTier::Balanced)
            )
            .unwrap()
            .provider,
            ProviderId::Codex
        );
    }

    #[test]
    fn exhausted_providers_fall_back_to_the_least_used_one() {
        let mut fixture = Fixture::new();
        for (provider, used) in [
            (ProviderId::Claude, 99.0),
            (ProviderId::Codex, 97.0),
            (ProviderId::Gemini, 100.0),
            (ProviderId::Mistral, 98.0),
        ] {
            fixture.quota.record(provider, used);
        }
        let policy = ProviderPolicy::default();
        let selected = select(
            &policy,
            &fixture.input(TaskKind::Implementation, ModelTier::Balanced),
        )
        .unwrap();
        assert_eq!(selected.provider, ProviderId::Codex);
        assert!(selected.quota_note.unwrap().contains("least-used"));
    }

    #[test]
    fn exhausted_providers_can_fail_the_route_instead() {
        let mut fixture = Fixture::new();
        for provider in ProviderId::ALL {
            fixture.quota.record(provider, 99.0);
        }
        let policy = ProviderPolicy {
            allow_over_limit_fallback: false,
            ..ProviderPolicy::default()
        };
        assert!(
            select(
                &policy,
                &fixture.input(TaskKind::Implementation, ModelTier::Balanced)
            )
            .is_none()
        );
    }

    #[test]
    fn a_tier_allowlist_restricts_providers() {
        let fixture = Fixture::new();
        let policy = ProviderPolicy {
            tier_providers: [(ModelTier::Frontier, vec![ProviderId::Claude])]
                .into_iter()
                .collect(),
            ..ProviderPolicy::default()
        };
        let selected = select(
            &policy,
            &fixture.input(TaskKind::Implementation, ModelTier::Frontier),
        )
        .unwrap();
        assert_eq!(selected.provider, ProviderId::Claude);
        let selected = select(
            &policy,
            &fixture.input(TaskKind::Implementation, ModelTier::Balanced),
        )
        .unwrap();
        assert_eq!(selected.provider, ProviderId::Codex);
    }

    #[test]
    fn avoided_and_preferred_providers_are_honoured() {
        let fixture = Fixture::new();
        let policy = ProviderPolicy {
            avoid: vec![ProviderId::Codex],
            prefer: vec![ProviderId::Mistral],
            ..ProviderPolicy::default()
        };
        let selected = select(
            &policy,
            &fixture.input(TaskKind::Implementation, ModelTier::Balanced),
        )
        .unwrap();
        assert_eq!(selected.provider, ProviderId::Mistral);
    }

    #[test]
    fn unknown_quota_can_be_avoided_when_others_report_theirs() {
        let mut fixture = Fixture::new();
        fixture.quota.record(ProviderId::Gemini, 50.0);
        let policy = ProviderPolicy {
            unknown_quota: UnknownQuota::Avoid,
            ..ProviderPolicy::default()
        };
        let selected = select(
            &policy,
            &fixture.input(TaskKind::Implementation, ModelTier::Balanced),
        )
        .unwrap();
        assert_eq!(selected.provider, ProviderId::Gemini);
    }

    #[test]
    fn session_context_usage_is_not_account_quota() {
        let metadata = [(
            ProviderId::Mistral,
            ProviderMetadata {
                model: None,
                quota_windows: vec![QuotaWindow {
                    label: "session context".into(),
                    used_percent: Some(80.0),
                    window_minutes: None,
                    resets_at: None,
                    source: QuotaSource::ProviderReported,
                }],
            },
        )]
        .into_iter()
        .collect();
        let snapshot = QuotaSnapshot::from_metadata(&metadata);
        assert!(snapshot.is_empty());
    }

    #[test]
    fn the_snapshot_keeps_the_worst_account_window() {
        let metadata = [(
            ProviderId::Codex,
            ProviderMetadata {
                model: None,
                quota_windows: vec![
                    QuotaWindow {
                        label: "primary".into(),
                        used_percent: Some(20.0),
                        window_minutes: None,
                        resets_at: None,
                        source: QuotaSource::ProviderReported,
                    },
                    QuotaWindow {
                        label: "secondary".into(),
                        used_percent: Some(65.0),
                        window_minutes: None,
                        resets_at: None,
                        source: QuotaSource::ProviderReported,
                    },
                    QuotaWindow {
                        label: "weekly".into(),
                        used_percent: None,
                        window_minutes: None,
                        resets_at: None,
                        source: QuotaSource::ProviderReported,
                    },
                ],
            },
        )]
        .into_iter()
        .collect();
        let snapshot = QuotaSnapshot::from_metadata(&metadata);
        assert_eq!(snapshot.used_percent(ProviderId::Codex), Some(65.0));
        assert_eq!(snapshot.headroom_percent(ProviderId::Codex), Some(35.0));
    }

    /// `ducky config --init` writes the default config, and TOML rejects a
    /// plain value emitted after a table, so the policy must survive a
    /// round-trip through the file it is persisted in.
    #[test]
    fn the_policy_round_trips_through_the_config_file() {
        let mut config = Config::default();
        config.routing.provider_policy = ProviderPolicy {
            strategy: RoutingStrategy::PreserveQuota,
            max_quota_used_percent: Some(80.0),
            prefer: vec![ProviderId::Claude],
            tier_providers: [(ModelTier::Frontier, vec![ProviderId::Claude])]
                .into_iter()
                .collect(),
            ..ProviderPolicy::default()
        };
        let text = toml::to_string_pretty(&config).unwrap();
        let parsed: Config = toml::from_str(&text).unwrap();
        assert_eq!(
            parsed.routing.provider_policy,
            config.routing.provider_policy
        );
        assert!(text.contains("[routing.provider_policy]"));
    }

    /// An older config file predates the policy and must still load.
    #[test]
    fn a_config_without_a_policy_uses_the_default() {
        let parsed: Config = toml::from_str(
            "[routing]\nadaptive_team = true\nreview_risky_tasks = true\ncooldown_seconds = 300\n",
        )
        .unwrap();
        assert_eq!(parsed.routing.provider_policy, ProviderPolicy::default());
    }

    #[test]
    fn strategy_and_assumption_parse_from_user_input() {
        assert_eq!(
            "quota-aware".parse::<RoutingStrategy>().unwrap(),
            RoutingStrategy::QuotaAware
        );
        assert_eq!(
            "preserve_quota".parse::<RoutingStrategy>().unwrap(),
            RoutingStrategy::PreserveQuota
        );
        // The three headline intents each answer to their plain-language name.
        assert_eq!(
            "always-least".parse::<RoutingStrategy>().unwrap(),
            RoutingStrategy::PreserveQuota
        );
        assert_eq!(
            "focus-one".parse::<RoutingStrategy>().unwrap(),
            RoutingStrategy::Capability
        );
        assert_eq!(
            "closest-reset".parse::<RoutingStrategy>().unwrap(),
            RoutingStrategy::SpendClosestToReset
        );
        assert!("nonsense".parse::<RoutingStrategy>().is_err());
        assert_eq!(
            "cautious".parse::<UnknownQuota>().unwrap(),
            UnknownQuota::Cautious
        );
    }
}
