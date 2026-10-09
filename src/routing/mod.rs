//! Choosing which provider serves a turn.
//!
//! [`route`] answers "who runs this prompt", combining the task's shape with
//! the [`policy`] the user configured and the quota the providers last reported.

pub mod policy;

use crate::{
    config::Config,
    provider::catalog::{ModelCatalog, SelectionMode},
    provider::{ProviderId, ProviderStatus},
    routing::policy::{PolicyInput, ProviderPolicy, ProviderScore, QuotaSnapshot, rank},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt, str::FromStr};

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

/// Suffixes of things you look at rather than read.
///
/// A prompt that points at one is multimodal whatever words it uses: "have a
/// look at @arch.svg" says nothing the word list catches, and it is exactly the
/// case this kind exists for. Ducky never opens the file — the provider does,
/// which is why naming it is enough (see §2.4 in the gap list).
const IMAGE_SUFFIXES: &[&str] = &[".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".bmp"];

impl TaskKind {
    pub fn classify(prompt: &str) -> Self {
        let text = prompt.to_ascii_lowercase();
        let contains = |terms: &[&str]| terms.iter().any(|term| text.contains(term));
        if contains(&["screenshot", "image", "diagram", "visual"]) || contains(IMAGE_SUFFIXES) {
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

    pub const ALL: [Self; 7] = [
        Self::Implementation,
        Self::Debugging,
        Self::Review,
        Self::Research,
        Self::LargeContext,
        Self::Multimodal,
        Self::General,
    ];

    /// The name a provider writes in `strengths` to claim this task.
    ///
    /// This is the entire vocabulary `strengths` accepts. A word outside it is
    /// not an error — it simply never matches — so anything that ships or
    /// validates a `strengths` list must check it against [`ALL`](TaskKind::ALL).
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

    /// Whether `strength` is a word the router understands.
    pub fn is_known_strength(strength: &str) -> bool {
        Self::ALL.iter().any(|task| task.strength() == strength)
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

/// Whether this turn gets an independent reviewer.
///
/// [`Auto`](ReviewMode::Auto) guesses from the prompt, which is only ever a
/// guess: see [`is_risky`]. The other two are the user saying so outright, and
/// they beat both the guess and the configuration — a person who asks for a
/// review has more information about the task than a keyword list does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewMode {
    /// Review when the prompt looks risky and the config allows it.
    #[default]
    Auto,
    /// Review this conversation's turns, whatever the prompt looks like.
    Always,
    /// Never review, even when the prompt looks risky.
    Never,
}

impl ReviewMode {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Always, Self::Never];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Never => "never",
        }
    }
}

impl fmt::Display for ReviewMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ReviewMode {
    type Err = ();
    fn from_str(value: &str) -> Result<Self, ()> {
        let value = value.trim().to_ascii_lowercase();
        if let Some(mode) = Self::ALL.into_iter().find(|mode| mode.as_str() == value) {
            return Ok(mode);
        }
        match value.as_str() {
            "on" | "yes" | "force" => Ok(Self::Always),
            "off" | "no" | "skip" => Ok(Self::Never),
            _ => Err(()),
        }
    }
}

/// One routing request: the prompt, what the user has locked, and the live
/// facts the policy needs.
pub struct RouteRequest<'a> {
    pub prompt: &'a str,
    pub has_images: bool,
    pub selection: &'a SelectionMode,
    pub catalog: &'a ModelCatalog,
    pub quota: &'a QuotaSnapshot,
    /// The policy in force, which is the configured one unless the session
    /// overrode it with `/routing`.
    pub policy: &'a ProviderPolicy,
    /// Whether the user asked for a reviewer, or left it to the guess.
    pub review: ReviewMode,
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
            has_images: false,
            selection,
            catalog,
            quota,
            policy,
            review: ReviewMode::default(),
        }
    }

    pub fn images(mut self, has_images: bool) -> Self {
        self.has_images = has_images;
        self
    }

    pub fn review(mut self, review: ReviewMode) -> Self {
        self.review = review;
        self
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
    let kind = if request.has_images {
        TaskKind::Multimodal
    } else {
        TaskKind::classify(request.prompt)
    };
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
    let wants_review = wants_review(config, request, kind);

    // A locked provider leads whatever the ranking says. It still gets a
    // reviewer when one was asked for: locking who does the work is not the same
    // as saying nobody may check it, and the ranking is still what picks who.
    if let Some(id) = request.selection.provider() {
        statuses.get(&id).filter(|status| status.available())?;
        let reviewer = wants_review.then(|| second(&scores, id)).flatten();
        return Some(RouteDecision {
            task_kind: kind,
            lead: id,
            reviewer,
            reason: match reviewer {
                Some(reviewer) => format!("explicit user override; reviewed by {reviewer}"),
                None => "explicit user override".into(),
            },
            scores: Vec::new(),
        });
    }

    let lead = scores.iter().find(|score| score.eligible())?;
    let reviewer = wants_review
        .then(|| second(&scores, lead.provider))
        .flatten();
    let reason = format!(
        "{} under the {} policy{}{}",
        kind.strength(),
        policy.strategy,
        lead.quota_note
            .as_ref()
            .map(|note| format!("; {note}"))
            .unwrap_or_default(),
        match request.review {
            ReviewMode::Always if reviewer.is_some() => "; independent review requested",
            _ if reviewer.is_some() => "; independent review added for task risk",
            _ => "",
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

/// Whether this turn gets a reviewer at all.
///
/// The user's explicit answer wins outright. Only when they have not given one
/// does the configuration, and then the guess, get a say — so `review_risky_tasks
/// = false` in `config.toml` turns off the *guessing*, not the feature.
fn wants_review(config: &Config, request: &RouteRequest<'_>, kind: TaskKind) -> bool {
    match request.review {
        ReviewMode::Always => true,
        ReviewMode::Never => false,
        ReviewMode::Auto => {
            config.routing.adaptive_team
                && config.routing.review_risky_tasks
                && (is_risky(request.prompt) || matches!(kind, TaskKind::Review))
        }
    }
}

/// The best eligible provider that is not the one leading. A reviewer whose
/// opinion is the lead's own opinion is not a second opinion, so there is no
/// reviewer at all when only one provider can run.
fn second(scores: &[ProviderScore], lead: ProviderId) -> Option<ProviderId> {
    scores
        .iter()
        .filter(|score| score.eligible())
        .map(|score| score.provider)
        .find(|provider| *provider != lead)
}

/// A guess at whether the work is risky, from words in the prompt.
///
/// It is a *guess*, and a coarse one: it fires on "delete this stray comment"
/// and stays quiet on "rewrite how we hand out session tokens". It is the
/// fallback for a user who has not said what they want — `/review` is how they
/// say it, and [`ReviewMode::Always`] does not consult this at all.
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
    use crate::{
        provider::QuotaKnowledge, provider::catalog::ModelTier, routing::policy::RoutingStrategy,
    };

    /// The router's whole job is sending a task to somebody who can do it, and
    /// an image named `arch.svg` is as multimodal as one called a diagram. The
    /// word list could only ever catch the prompts that described the picture
    /// instead of pointing at it.
    #[test]
    fn a_prompt_that_points_at_a_picture_is_multimodal_whatever_it_calls_it() {
        for prompt in [
            "have a look at @docs/arch.svg",
            "why is @out.png wrong?",
            "compare @before.JPEG and @after.jpeg",
        ] {
            assert_eq!(
                TaskKind::classify(prompt),
                TaskKind::Multimodal,
                "{prompt:?}"
            );
        }
        // The words still work, for the prompt that describes rather than points.
        assert_eq!(
            TaskKind::classify("the diagram is wrong"),
            TaskKind::Multimodal
        );
    }

    #[test]
    fn naming_an_ordinary_file_is_not_multimodal() {
        assert_eq!(
            TaskKind::classify("fix @src/main.rs"),
            TaskKind::Implementation
        );
        assert_eq!(TaskKind::classify("read @notes.md"), TaskKind::General);
    }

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

    fn decide_review(prompt: &str, selection: SelectionMode, review: ReviewMode) -> RouteDecision {
        let config = Config::default();
        let catalog = ModelCatalog::default();
        let quota = QuotaSnapshot::default();
        route(
            &config,
            &statuses(),
            &RouteRequest::new(
                prompt,
                &selection,
                &catalog,
                &quota,
                &config.routing.provider_policy,
            )
            .review(review),
        )
        .unwrap()
    }

    /// The keyword guess says this prompt is dull. The user says otherwise, and
    /// the user wins — this is the whole point of `/review`.
    #[test]
    fn an_asked_for_review_happens_however_dull_the_prompt_looks() {
        let decision = decide_review(
            "Tidy up the imports",
            SelectionMode::default(),
            ReviewMode::Always,
        );
        let reviewer = decision.reviewer.expect("the user asked for a reviewer");
        assert_ne!(reviewer, decision.lead, "a reviewer is a second opinion");
    }

    /// The mirror image: the guess wants to review, and the user has said not to.
    #[test]
    fn a_refused_review_does_not_happen_however_risky_the_prompt_looks() {
        let decision = decide_review(
            "Rewrite the payment migration",
            SelectionMode::default(),
            ReviewMode::Never,
        );
        assert_eq!(decision.reviewer, None);
        assert!(
            decide_review(
                "Rewrite the payment migration",
                SelectionMode::default(),
                ReviewMode::Auto
            )
            .reviewer
            .is_some(),
            "the same prompt on auto is exactly the case Never is overriding"
        );
    }

    /// Locking the lead says who does the work. It does not say nobody may check
    /// it — and before `/review` existed, an explicit lock silently dropped the
    /// reviewer on the floor.
    #[test]
    fn a_locked_provider_can_still_be_reviewed_by_someone_else() {
        let decision = decide_review(
            "Tidy up the imports",
            SelectionMode::Provider {
                provider: ProviderId::Codex,
                tier: ModelTier::default(),
            },
            ReviewMode::Always,
        );
        assert_eq!(decision.lead, ProviderId::Codex);
        let reviewer = decision
            .reviewer
            .expect("a lock is not a refusal to review");
        assert_ne!(reviewer, ProviderId::Codex);
    }

    /// `/agents off` silences Ducky's own guessing, but an explicit `/review` is
    /// not a guess. `Conversation::review_mode` is the one place that reconciles
    /// them, so it is what is asserted here.
    #[test]
    fn turning_sub_agents_off_suppresses_the_guess_but_not_an_explicit_request() {
        use crate::session::Conversation;
        let mut conversation = Conversation::new(std::path::PathBuf::from("/tmp"));
        conversation.subagents = false;

        conversation.review = ReviewMode::Auto;
        assert_eq!(conversation.review_mode(), ReviewMode::Never);

        conversation.review = ReviewMode::Always;
        assert_eq!(conversation.review_mode(), ReviewMode::Always);
    }

    #[test]
    fn review_mode_parses_the_words_a_user_would_type() {
        for mode in ReviewMode::ALL {
            assert_eq!(mode.as_str().parse(), Ok(mode));
        }
        assert_eq!("on".parse(), Ok(ReviewMode::Always));
        assert_eq!("off".parse(), Ok(ReviewMode::Never));
        assert!("maybe".parse::<ReviewMode>().is_err());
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
