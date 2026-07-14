use crate::{
    config::Config,
    models::{ModelCatalog, SelectionMode},
    provider::{ProviderId, ProviderStatus},
    routing_policy::{PolicyInput, ProviderPolicy, ProviderScore, QuotaSnapshot, rank},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskKind {
    Implementation,
    Debugging,
    Review,
    Research,
    LargeContext,
    Multimodal,
    General,
}

impl TaskKind {
    pub fn classify(prompt: &str) -> Self {
        let text = prompt.to_ascii_lowercase();
        let contains = |terms: &[&str]| terms.iter().any(|term| text.contains(term));
        if contains(&["screenshot", "image", "diagram", "visual"]) {
            Self::Multimodal
        } else if contains(&["review", "audit", "security", "vulnerability"]) {
            Self::Review
        } else if contains(&["debug", "bug", "failing", "crash", "error"]) {
            Self::Debugging
        } else if contains(&["research", "compare", "investigate", "look up"]) {
            Self::Research
        } else if contains(&[
            "whole repo",
            "entire codebase",
            "large context",
            "architecture",
        ]) {
            Self::LargeContext
        } else if contains(&["implement", "build", "create", "add ", "refactor", "fix "]) {
            Self::Implementation
        } else {
            Self::General
        }
    }

    pub fn strength(self) -> &'static str {
        match self {
            Self::Implementation => "implementation",
            Self::Debugging => "debugging",
            Self::Review => "review",
            Self::Research => "research",
            Self::LargeContext => "large-context",
            Self::Multimodal => "multimodal",
            Self::General => "analysis",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteDecision {
    pub task_kind: TaskKind,
    pub lead: ProviderId,
    pub reviewer: Option<ProviderId>,
    pub reason: String,
    /// Every provider the policy considered, best first, so the UI can explain
    /// the choice and the providers it passed over.
    #[serde(default)]
    pub scores: Vec<ProviderScore>,
}

/// One routing request: the prompt, what the user has locked, and the live
/// facts the policy needs.
pub struct RouteRequest<'a> {
    pub prompt: &'a str,
    pub selection: &'a SelectionMode,
    pub catalog: &'a ModelCatalog,
    pub quota: &'a QuotaSnapshot,
    /// The policy in force, which is the configured one unless the session
    /// overrode it with `/routing`.
    pub policy: &'a ProviderPolicy,
}

impl<'a> RouteRequest<'a> {
    pub fn new(
        prompt: &'a str,
        selection: &'a SelectionMode,
        catalog: &'a ModelCatalog,
        quota: &'a QuotaSnapshot,
        policy: &'a ProviderPolicy,
    ) -> Self {
        Self {
            prompt,
            selection,
            catalog,
            quota,
            policy,
        }
    }
}

/// Chooses the lead provider, and a reviewer when policy calls for one.
///
/// A user-locked provider or model always wins: the policy shapes automatic
/// routing, it never overrides an explicit choice.
pub fn route(
    config: &Config,
    statuses: &BTreeMap<ProviderId, ProviderStatus>,
    request: &RouteRequest<'_>,
) -> Option<RouteDecision> {
    let kind = TaskKind::classify(request.prompt);
    if let Some(id) = request.selection.provider() {
        return statuses
            .get(&id)
            .filter(|status| status.available())
            .map(|_| RouteDecision {
                task_kind: kind,
                lead: id,
                reviewer: None,
                reason: "explicit user override".into(),
                scores: Vec::new(),
            });
    }
    let policy = request.policy;
    let scores = rank(
        policy,
        &PolicyInput {
            task: kind,
            tier: request.selection.tier(),
            statuses,
            providers: &config.providers,
            catalog: request.catalog,
            quota: request.quota,
        },
    );
    let lead = scores.iter().find(|score| score.eligible())?;
    let risky = is_risky(request.prompt) || matches!(kind, TaskKind::Review);
    let reviewer = (config.routing.adaptive_team && config.routing.review_risky_tasks && risky)
        .then(|| {
            scores
                .iter()
                .filter(|score| score.eligible())
                .map(|score| score.provider)
                .find(|provider| *provider != lead.provider)
        })
        .flatten();
    let reason = format!(
        "{} under the {} policy{}{}",
        kind.strength(),
        policy.strategy,
        lead.quota_note
            .as_ref()
            .map(|note| format!("; {note}"))
            .unwrap_or_default(),
        if reviewer.is_some() {
            "; independent review added for task risk"
        } else {
            ""
        }
    );
    Some(RouteDecision {
        task_kind: kind,
        lead: lead.provider,
        reviewer,
        reason,
        scores,
    })
}

fn is_risky(prompt: &str) -> bool {
    let text = prompt.to_ascii_lowercase();
    [
        "migration",
        "database",
        "auth",
        "security",
        "payment",
        "production",
        "delete",
        "breaking",
    ]
    .iter()
    .any(|term| text.contains(term))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{models::ModelTier, provider::QuotaKnowledge, routing_policy::RoutingStrategy};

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

    fn decide(config: &Config, prompt: &str, quota: &QuotaSnapshot) -> RouteDecision {
        let selection = SelectionMode::default();
        let catalog = ModelCatalog::default();
        route(
            config,
            &statuses(),
            &RouteRequest::new(
                prompt,
                &selection,
                &catalog,
                quota,
                &config.routing.provider_policy,
            ),
        )
        .unwrap()
    }

    #[test]
    fn routes_implementation_to_codex() {
        let decision = decide(
            &Config::default(),
            "Implement a parser",
            &QuotaSnapshot::default(),
        );
        assert_eq!(decision.lead, ProviderId::Codex);
        assert_eq!(decision.reviewer, None);
    }

    #[test]
    fn adds_reviewer_for_security_work() {
        let decision = decide(
            &Config::default(),
            "Implement authentication security",
            &QuotaSnapshot::default(),
        );
        assert!(decision.reviewer.is_some());
        assert_ne!(decision.reviewer, Some(decision.lead));
    }

    #[test]
    fn a_quota_policy_moves_the_lead_off_an_exhausted_provider() {
        let mut config = Config::default();
        config.routing.provider_policy.strategy = RoutingStrategy::PreserveQuota;
        let mut quota = QuotaSnapshot::default();
        quota.record(ProviderId::Codex, 90.0);
        quota.record(ProviderId::Claude, 5.0);
        let decision = decide(&config, "Implement a parser", &quota);
        assert_eq!(decision.lead, ProviderId::Claude);
        assert!(decision.reason.contains("preserve-quota"));
        assert!(decision.reason.contains("5% of quota used"));
    }

    #[test]
    fn a_user_lock_bypasses_the_policy() {
        let mut config = Config::default();
        config.routing.provider_policy.avoid = vec![ProviderId::Gemini];
        let selection = SelectionMode::Provider {
            provider: ProviderId::Gemini,
            tier: ModelTier::Fast,
        };
        let catalog = ModelCatalog::default();
        let quota = QuotaSnapshot::default();
        let decision = route(
            &config,
            &statuses(),
            &RouteRequest::new(
                "Implement a parser",
                &selection,
                &catalog,
                &quota,
                &config.routing.provider_policy,
            ),
        )
        .unwrap();
        assert_eq!(decision.lead, ProviderId::Gemini);
    }

    #[test]
    fn no_eligible_provider_fails_the_route() {
        let mut config = Config::default();
        config.routing.provider_policy.avoid = ProviderId::ALL.to_vec();
        let selection = SelectionMode::default();
        let catalog = ModelCatalog::default();
        let quota = QuotaSnapshot::default();
        assert!(
            route(
                &config,
                &statuses(),
                &RouteRequest::new(
                    "Implement a parser",
                    &selection,
                    &catalog,
                    &quota,
                    &config.routing.provider_policy,
                ),
            )
            .is_none()
        );
    }
}
