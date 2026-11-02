//! Driving one turn from a prompt to an answer.
//!
//! The orchestrator is what sits between the UI and the providers. It routes the
//! turn, asks whether the directory may be worked in, spends the request, runs a
//! reviewer if one is warranted, and records the whole thing in the ledger.
//!
//! It narrates as it goes ([`ChatProgress`]) rather than returning only at the
//! end, so a caller can show an answer while it is still being written. A caller
//! that passes no progress channel simply gets the finished [`ChatResult`].
//!
//! **A turn may outlive the provider that started it.** If the lead runs out of
//! quota, that is not a failed turn: the provider is put in cooldown, the turn is
//! re-routed to one that has quota left, and the new provider is handed the whole
//! conversation ([`Conversation::continue_with`]) so it picks up where the other
//! left off. This is why the orchestrator is given the conversation rather than a
//! finished prompt string — only something that can rebuild the prompt for a
//! different provider can change its mind about who is serving the turn.

use crate::{
    agent::event::RunEvent,
    agent::tree::{AgentRun, RunRole},
    config::Config,
    confirm::Confirmations,
    provider::catalog::{ModelCatalog, ModelTier, ResolvedModel, SelectionMode},
    provider::limits::{self, Exhaustion},
    provider::metadata::ModelIdentity,
    provider::{
        AgentAdapter, AgentOutput, CommandAdapter, EventSink, ImageAttachment, InteractionReceiver,
        ProviderHomes, ProviderId, ProviderStatus, RunRequest,
        doctor::{Doctor, DoctorReport, Version},
    },
    routing::policy::{ProviderPolicy, QuotaSnapshot},
    routing::{RouteDecision, RouteRequest, route},
    session::{Conversation, Turn},
    store::{ConversationSummary, DuckyStatistics, SessionRecord, SessionStatus, Store},
    trust::preflight::{self, TrustRequest},
    trust::{Trust, TrustStore},
    usage::quota::ProviderMetadata,
    worktree::WorktreeManager,
};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::{
    sync::mpsc,
    task::{JoinHandle, JoinSet},
    time::{Duration, timeout},
};

/// How long a status probe may take before the panel gives up and draws what it
/// has. Short: the user is watching a frame render.
const UI_STATUS_TIMEOUT: Duration = Duration::from_secs(2);
/// The same probe when routing depends on the answer. Longer, because picking
/// the wrong provider costs more than the wait.
const ROUTING_STATUS_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a probe's answer stands before routing asks the CLIs again.
///
/// Every turn used to run `<cli> --version` for all five providers before it
/// was routed — a second of Node start-up, per turn, to learn what the previous
/// turn had learned. The answer changes when a CLI is installed or removed,
/// which is a thing that happens on the scale of minutes; this is the longest
/// such a change can go unnoticed, and `r` in the status panel asks at once.
const STATUS_CACHE_TTL: Duration = Duration::from_secs(60);

/// What the provider CLIs said when last asked, and when that was.
#[derive(Clone)]
struct ProbedStatuses {
    at: Instant,
    statuses: BTreeMap<ProviderId, ProviderStatus>,
}

pub struct Orchestrator {
    config: Config,
    adapters: BTreeMap<ProviderId, Arc<dyn AgentAdapter>>,
    store: Store,
    confirm: Confirmations,
    catalog: ModelCatalog,
    /// Routing inputs that change while Ducky runs: the quota the providers
    /// last reported, and a session override of the configured policy.
    routing: Mutex<RoutingState>,
    /// The last probe of the provider CLIs, shared with the panel's own refresh
    /// so a turn sent right after one does not ask the same question again.
    statuses: Arc<Mutex<Option<ProbedStatuses>>>,
    /// The directories the user has vouched for, and those they have refused.
    trust: Mutex<TrustStore>,
    /// Where the provider CLIs keep their own state, for the little Ducky reads
    /// of it. Nowhere, unless [`Orchestrator::new`] says.
    homes: ProviderHomes,
    /// Where to read observed usage from. `None` is this machine's own ledger.
    usage_database: Option<PathBuf>,
    native_usage_enabled: bool,
}

#[derive(Debug, Default)]
struct RoutingState {
    quota: QuotaSnapshot,
    policy_override: Option<ProviderPolicy>,
    /// Providers that told Ducky they are out of quota, and when they said they
    /// would serve again. Routing already skips a provider whose
    /// [`ProviderStatus::cooldown_until`] is in the future; this is what finally
    /// sets it.
    cooldowns: BTreeMap<ProviderId, DateTime<Utc>>,
}
pub struct ChatResult {
    pub decision: RouteDecision,
    pub primary: AgentOutput,
    pub primary_model: ResolvedModel,
    pub reviewer: Option<AgentOutput>,
    pub reviewer_model: Option<ResolvedModel>,
    /// Providers that ran out of quota mid-turn and were replaced. Empty for the
    /// ordinary turn; the UI says so when it is not.
    pub failovers: Vec<Failover>,
}

/// A provider handing a turn over because its quota is spent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failover {
    pub from: ProviderId,
    pub to: ProviderId,
    pub reason: String,
    pub resumes_at: Option<DateTime<Utc>>,
}
/// What the UI hears while a turn is in flight.
///
/// `Event` carries the provider's narration as it arrives, so the transcript
/// fills in live. The other variants are Ducky's own orchestration — routing and
/// the decision to review — which no provider knows about.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatProgress {
    Routing,
    RunStarting {
        role: RunRole,
        provider: ProviderId,
        model: ModelIdentity,
        reviewer: Option<ProviderId>,
    },
    Event {
        role: RunRole,
        event: RunEvent,
    },
    RunFinished {
        role: RunRole,
        success: bool,
    },
    /// The lead ran out of quota and the turn is moving to another provider,
    /// which will be handed the conversation so far.
    FailingOver {
        failover: Failover,
    },
    ReviewerSkipped,
}

/// One turn, as the caller asks for it: continue this conversation with this
/// message, and narrate it here.
///
/// The conversation carries the rest — the directory, the provider or model the
/// user locked, the approval mode, whether sub-agents are wanted — because those
/// are properties of the conversation being had, not of one message in it, and
/// because a turn that re-routes itself has to be able to ask the conversation
/// how a *different* provider should be spoken to.
pub struct ChatRequest<'a> {
    pub conversation: &'a Conversation,
    pub input: &'a str,
    pub images: &'a [ImageAttachment],
    pub progress: Option<mpsc::UnboundedSender<ChatProgress>>,
    pub interactions: Option<InteractionReceiver>,
}

impl<'a> ChatRequest<'a> {
    pub fn new(conversation: &'a Conversation, input: &'a str) -> Self {
        Self {
            conversation,
            input,
            images: &[],
            progress: None,
            interactions: None,
        }
    }

    pub fn images(mut self, images: &'a [ImageAttachment]) -> Self {
        self.images = images;
        self
    }

    /// Narrate the turn to `progress` while it runs.
    pub fn narrated(mut self, progress: mpsc::UnboundedSender<ChatProgress>) -> Self {
        self.progress = Some(progress);
        self
    }

    pub fn interactive(mut self, interactions: InteractionReceiver) -> Self {
        self.interactions = Some(interactions);
        self
    }
}

/// How one provider's go at a turn ended. A third possibility — it broke — is an
/// `Err`, because that is what it is.
enum Attempt<'a> {
    Answered {
        output: AgentOutput,
        model: ResolvedModel,
        session: SessionLifecycle<'a>,
    },
    /// The provider declined: its quota is spent. Nothing is wrong, and the turn
    /// is not over.
    Exhausted {
        exhaustion: Exhaustion,
        output: AgentOutput,
        run: Box<AgentRun>,
    },
}

/// Routing failed. If providers dropped out of the running on the way here, that
/// is the reason, and it is the one worth reporting.
fn exhausted_everything(error: anyhow::Error, failovers: &[Failover]) -> anyhow::Error {
    let Some(first) = failovers.first() else {
        return error;
    };
    anyhow::anyhow!(
        "every provider that could take this conversation is out of quota: {}.\n\n{error}",
        failovers
            .iter()
            .map(|failover| failover.from.to_string())
            .chain(std::iter::once(first.to.to_string()))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeSessionSpec {
    pub provider: ProviderId,
    pub model: ResolvedModel,
    pub command: String,
    pub args: Vec<String>,
    pub environment: Vec<(String, String)>,
    pub workspace_consent: Option<crate::trust::WorkspaceConsent>,
}

impl NativeSessionSpec {
    pub fn with_workspace_consent(
        mut self,
        consent: Option<crate::trust::WorkspaceConsent>,
    ) -> Self {
        if let Some(consent) = &consent {
            self.args
                .extend(crate::trust::native::args(self.provider, consent));
        }
        self.workspace_consent = consent;
        self
    }
}
struct SessionLifecycle<'a> {
    store: &'a Store,
    id: String,
    finished: bool,
}

impl<'a> SessionLifecycle<'a> {
    fn new(store: &'a Store, id: String) -> Self {
        Self {
            store,
            id,
            finished: false,
        }
    }

    fn finish(&mut self, status: SessionStatus) -> Result<()> {
        self.store.finish_session(&self.id, status)?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for SessionLifecycle<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self
                .store
                .finish_session(&self.id, SessionStatus::Cancelled);
        }
    }
}
pub struct RunResult {
    pub session_id: String,
    pub decision: RouteDecision,
    pub lead: AgentOutput,
    pub review: Option<AgentOutput>,
    /// The lead's worktree, when it was kept: it holds changes the user declined
    /// to apply, and is the only copy of them. Applied or empty work leaves no
    /// worktree behind.
    pub worktree: Option<PathBuf>,
    pub integrated: bool,
}

impl Orchestrator {
    /// The orchestrator the binary runs: this machine's ledger, the user's
    /// remembered trust answers, and the provider CLIs' real homes.
    pub fn new(config: Config, assume_yes: bool) -> Result<Self> {
        Ok(Self::with_store(config, assume_yes, Store::open()?)
            .with_trust(TrustStore::load())
            .with_provider_homes(ProviderHomes::from_environment()))
    }

    /// An orchestrator writing to a store of the caller's choosing. Tests use it
    /// to keep their turns out of the user's own ledger.
    ///
    /// The trust store it starts with is **in memory**, for the same reason: the
    /// ledger is not the only file an orchestrator writes to, and a seam that
    /// isolates one of the two is a seam that reads like it isolated both. The
    /// providers' homes start as **nowhere** for the same reason again — the
    /// files Ducky reads of a provider's are the developer's own in a test.
    /// [`Orchestrator::new`] asks for all three explicitly.
    pub fn with_store(config: Config, assume_yes: bool, store: Store) -> Self {
        let homes = ProviderHomes::none();
        let adapters = command_adapters(&config, &homes);
        Self {
            confirm: Confirmations::new(config.policy.clone(), assume_yes),
            config,
            adapters,
            store,
            catalog: ModelCatalog::default(),
            routing: Mutex::new(RoutingState::default()),
            statuses: Arc::new(Mutex::new(None)),
            trust: Mutex::new(TrustStore::default()),
            homes,
            usage_database: None,
            native_usage_enabled: true,
        }
    }

    /// Where the provider CLIs keep their state, for what Ducky reads of it:
    /// Vibe's trusted folders and saved sessions. See [`ProviderHomes`].
    ///
    /// Rebuilds the command adapters, since they are what read a provider's
    /// saved session — so this comes before [`with_adapters`](Self::with_adapters)
    /// when a test supplies its own.
    #[must_use]
    pub fn with_provider_homes(mut self, homes: ProviderHomes) -> Self {
        self.adapters = command_adapters(&self.config, &homes);
        self.statuses = Arc::new(Mutex::new(None));
        self.homes = homes;
        self
    }

    /// Read the usage ledger from `path` rather than from this machine's own.
    ///
    /// The panels show observed usage, and `usage::open` finds that in the
    /// user's data directory — so a test that opens `/usage` or `/stats` folds
    /// the developer's real history into its assertions unless it says
    /// otherwise. See AGENTS.md: every file Ducky owns has a seam, and this is
    /// the one the interface was missing.
    #[must_use]
    pub fn with_usage_database(mut self, path: PathBuf) -> Self {
        self.usage_database = Some(path);
        self
    }

    /// A connection to whichever usage ledger this orchestrator reads.
    pub fn usage_database(&self) -> Result<rusqlite::Connection> {
        match &self.usage_database {
            Some(path) => crate::usage::open_at(path),
            None => crate::usage::open(),
        }
    }

    /// Disable account and provider-session probes for an isolated fixture.
    #[must_use]
    pub fn without_native_usage(mut self) -> Self {
        self.native_usage_enabled = false;
        self
    }

    pub(crate) fn native_usage_enabled(&self) -> bool {
        self.native_usage_enabled
    }

    /// The remembered trust answers this orchestrator honours and adds to.
    #[must_use]
    pub fn with_trust(mut self, trust: TrustStore) -> Self {
        self.trust = Mutex::new(trust);
        self
    }

    /// The providers this orchestrator runs a turn on.
    ///
    /// Every adapter is a [`CommandAdapter`] in production — a real CLI, as a
    /// subprocess — which is why the paths that pick *between* providers went so
    /// long without tests: reaching them meant putting an executable on disk.
    /// A test supplies its own [`AgentAdapter`] here instead.
    #[must_use]
    pub fn with_adapters(mut self, adapters: BTreeMap<ProviderId, Arc<dyn AgentAdapter>>) -> Self {
        self.adapters = adapters;
        // Whatever was learned about the old adapters says nothing about these.
        self.statuses = Arc::new(Mutex::new(None));
        self
    }

    /// The user's answer for `cwd`, if they have given one.
    pub fn directory_trust(&self, cwd: &Path) -> Option<Trust> {
        self.trust_store().decision(cwd)
    }

    /// The question `provider` raises about working in `cwd`, if it raises one.
    /// See [`preflight::request`]; the interface asks here rather than
    /// `preflight` directly, because answering needs to know where the provider
    /// keeps its own trust file, and only the orchestrator does.
    pub fn trust_request(&self, provider: ProviderId, cwd: &Path) -> Option<TrustRequest> {
        preflight::request(provider, cwd, &self.homes)
    }

    pub fn workspace_consent(&self, cwd: &Path) -> Option<crate::trust::WorkspaceConsent> {
        self.trust_store().workspace_consent(cwd)
    }

    pub fn answer_workspace_trust(&self, cwd: &Path, trust: Trust, remember: bool) -> Result<()> {
        self.trust_store().record_workspace(cwd, trust, remember)
    }

    /// Records the user's answer. `remember` is the "don't ask again" checkbox;
    /// without it the answer applies to this session only.
    pub fn answer_directory_trust(&self, cwd: &Path, trust: Trust, remember: bool) -> Result<()> {
        self.trust_store().record(cwd, trust, remember)
    }

    fn trust_store(&self) -> std::sync::MutexGuard<'_, TrustStore> {
        self.trust
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The provider-selection policy in force: the session override when the
    /// user set one with `/routing`, otherwise the configured policy.
    pub fn provider_policy(&self) -> ProviderPolicy {
        self.routing_state()
            .policy_override
            .clone()
            .unwrap_or_else(|| self.config.routing.provider_policy.clone())
    }

    /// Overrides the configured policy for this session only. `None` restores
    /// the policy from `config.toml`.
    pub fn set_provider_policy(&self, policy: Option<ProviderPolicy>) {
        self.routing_state().policy_override = policy;
    }

    /// Feeds freshly observed provider quota into routing. Only account-level
    /// windows are kept; see [`QuotaSnapshot`].
    pub fn update_quota(&self, metadata: &BTreeMap<ProviderId, ProviderMetadata>) {
        let snapshot = QuotaSnapshot::from_metadata(metadata);
        if !snapshot.is_empty() {
            self.routing_state().quota = snapshot;
        }
    }

    pub fn quota_snapshot(&self) -> QuotaSnapshot {
        self.routing_state().quota.clone()
    }

    /// Takes a provider out of the running until its quota resets.
    ///
    /// Recorded rather than acted on: the cooldown is stamped onto the provider's
    /// status, and every existing routing rule already refuses an unavailable
    /// provider. Nothing here needs to know how routing works.
    pub fn begin_cooldown(&self, exhaustion: &Exhaustion) -> DateTime<Utc> {
        let fallback = chrono::Duration::seconds(
            self.config
                .routing
                .cooldown_seconds
                .try_into()
                .unwrap_or(i64::MAX),
        );
        let until = exhaustion.cooldown_until(fallback, Utc::now());
        self.routing_state()
            .cooldowns
            .insert(exhaustion.provider, until);
        until
    }

    /// The providers currently sitting out, and until when. `/status` reports it.
    pub fn cooldowns(&self) -> BTreeMap<ProviderId, DateTime<Utc>> {
        let now = Utc::now();
        let mut state = self.routing_state();
        state.cooldowns.retain(|_, until| *until > now);
        state.cooldowns.clone()
    }

    fn routing_state(&self) -> std::sync::MutexGuard<'_, RoutingState> {
        self.routing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub fn catalog(&self) -> &ModelCatalog {
        &self.catalog
    }
    pub fn attachment_directory(&self) -> PathBuf {
        self.store.attachment_directory()
    }

    pub fn config(&self) -> &Config {
        &self.config
    }
    /// Asks every provider CLI what it is, off the thread that is drawing. This
    /// is the panel's refresh: it always asks, and what it learns is kept for
    /// the next turn to route by.
    pub fn spawn_statuses(&self) -> JoinHandle<BTreeMap<ProviderId, ProviderStatus>> {
        let adapters = self.adapters.clone();
        let cache = Arc::clone(&self.statuses);
        tokio::spawn(async move {
            let statuses = probe_statuses(adapters, UI_STATUS_TIMEOUT).await;
            remember_statuses(&cache, &statuses);
            statuses
        })
    }

    /// The last probe, if it is recent enough to route by.
    fn fresh_statuses(&self) -> Option<BTreeMap<ProviderId, ProviderStatus>> {
        self.statuses
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .filter(|probed| probed.at.elapsed() < STATUS_CACHE_TTL)
            .map(|probed| probed.statuses.clone())
    }
    /// The executable configured for each provider. Anything that spawns a
    /// provider CLI outside of an [`AgentAdapter`] must go through this rather
    /// than guessing the binary's name.
    pub fn provider_commands(&self) -> BTreeMap<ProviderId, String> {
        self.config
            .providers
            .iter()
            .map(|(id, provider)| (*id, provider.command.clone()))
            .collect()
    }
    /// What every provider looks like right now: whether it is installed, and
    /// whether it is serving. A provider that ran out of quota is *installed and
    /// not serving*, which is a state `ProviderStatus` already knows how to be.
    pub async fn statuses(&self) -> BTreeMap<ProviderId, ProviderStatus> {
        let mut result = match self.fresh_statuses() {
            Some(statuses) => statuses,
            None => {
                let statuses = probe_statuses(self.adapters.clone(), ROUTING_STATUS_TIMEOUT).await;
                remember_statuses(&self.statuses, &statuses);
                for status in statuses.values() {
                    let _ = self.store.observe(status);
                }
                statuses
            }
        };
        // Cooldowns are laid over the answer rather than kept in it: a provider
        // that ran out of quota a minute into the hour is still installed, and
        // the cache must not remember it as anything else.
        let cooldowns = self.cooldowns();
        for status in result.values_mut() {
            if let Some(until) = cooldowns.get(&status.id) {
                status.cooldown_until = Some(*until);
            }
        }
        result
    }

    /// Checks installed provider CLIs against Ducky's compatibility policy and public release registries.
    /// This is separate from routing's quick availability probe because it may use the network.
    pub async fn doctor(&self) -> DoctorReport {
        Doctor::new().check(self.statuses().await).await
    }

    /// Runs one turn of `conversation`, and keeps running it until a provider
    /// with quota left has served it.
    ///
    /// A provider that reports itself out of quota has not failed the turn — it
    /// has declined it. It goes into cooldown, the turn is re-routed, and the
    /// provider that takes over is handed the conversation so far, so the user's
    /// next answer continues the same conversation in a different voice rather
    /// than starting a new one. A provider is tried once: it is in cooldown by
    /// the time the turn comes back around, so the loop always terminates.
    pub async fn chat(&self, request: ChatRequest<'_>) -> Result<ChatResult> {
        anyhow::ensure!(
            request.images.len() <= 20,
            "Attach at most 20 images to one message"
        );
        for image in request.images {
            image.bytes()?;
        }
        let conversation = request.conversation;
        let input = request.input;
        let progress = request.progress.clone();
        // Interrupted attempts are context for this request, never completed
        // turns in the user's stored conversation.
        let mut conversation = conversation.clone();
        if let Some(origin) = &conversation.native_origin {
            conversation.selection = conversation
                .selection_for_provider_restore(origin.provider)
                .map_err(anyhow::Error::msg)?;
            anyhow::ensure!(
                conversation.continue_with(origin.provider, input).resumes(),
                "This restored {} chat cannot resume because its latest native session identifier is unavailable. Use /new to start a separate conversation.",
                origin.provider,
            );
        }
        let cwd = conversation.cwd.clone();
        let mut failovers: Vec<Failover> = Vec::new();
        loop {
            notify(&progress, ChatProgress::Routing);
            let statuses = self.statuses().await;
            let decision = self
                .decide_images(&conversation, input, !request.images.is_empty(), &statuses)
                .map_err(|error| exhausted_everything(error, &failovers))?;
            let trusted = self.vouched_for(decision.lead, &conversation)?;
            let attempt = self
                .attempt(&conversation, &request, &decision, trusted)
                .await?;
            let (primary, primary_model, mut session) = match attempt {
                Attempt::Answered {
                    output,
                    model,
                    session,
                } => (output, model, session),
                Attempt::Exhausted {
                    exhaustion,
                    output,
                    mut run,
                } => {
                    let failover = self
                        .hand_over(
                            &conversation,
                            input,
                            !request.images.is_empty(),
                            exhaustion,
                            output,
                        )
                        .await?;
                    notify(
                        &progress,
                        ChatProgress::FailingOver {
                            failover: failover.clone(),
                        },
                    );
                    // The successor must know what happened in this very turn,
                    // especially when the first provider changed files before
                    // exhausting its quota. Use the already normalized stream,
                    // not a second interpretation of its raw JSON log.
                    run.apply(RunEvent::Text {
                        path: Default::default(),
                        chunk: "\nThis attempt stopped because its quota was exhausted. Inspect the current files and existing work before continuing; do not blindly repeat completed actions.".into(),
                    });
                    // Current images stay on ChatRequest across attempts. Replaying
                    // them here too would duplicate the same attachment blocks.
                    conversation.record(Turn::new(input.to_owned(), vec![*run]));
                    failovers.push(failover);
                    continue;
                }
            };
            let (reviewer, reviewer_model) = self
                .review(&decision, input, request.images, &cwd, trusted, &progress)
                .await;
            session.finish(SessionStatus::Complete)?;
            return Ok(ChatResult {
                decision,
                primary,
                primary_model,
                reviewer,
                reviewer_model,
                failovers,
            });
        }
    }

    /// Who serves this turn.
    ///
    /// Routing decides, with one addition: the provider that answered the
    /// previous turn keeps the conversation if it still can. Continuity is worth
    /// something — it is the difference between resuming a provider's session and
    /// replaying the conversation at it — but it is not worth more than the
    /// policy, so a provider that is in cooldown, over its quota limit, or
    /// excluded loses the conversation to whoever routing picks instead. That
    /// sentence is the whole of "switch provider when one runs out".
    #[cfg(test)]
    fn decide(
        &self,
        conversation: &Conversation,
        input: &str,
        statuses: &BTreeMap<ProviderId, ProviderStatus>,
    ) -> Result<RouteDecision> {
        self.decide_images(conversation, input, false, statuses)
    }

    fn decide_images(
        &self,
        conversation: &Conversation,
        input: &str,
        has_images: bool,
        statuses: &BTreeMap<ProviderId, ProviderStatus>,
    ) -> Result<RouteDecision> {
        let selection = match &conversation.native_origin {
            Some(origin) => conversation
                .selection_for_provider_restore(origin.provider)
                .map_err(anyhow::Error::msg)?,
            None => conversation.selection.clone(),
        };
        let policy = self.provider_policy();
        let quota = self.quota_snapshot();
        let mut decision = route(
            &self.config,
            statuses,
            &RouteRequest::new(input, &selection, &self.catalog, &quota, &policy)
                .images(has_images)
                .review(conversation.review_mode()),
        )
        .context("no provider satisfies the routing policy and is currently available")?;
        if let Some(previous) = conversation.last_provider()
            && previous != decision.lead
            && conversation
                .selection
                .provider()
                .is_none_or(|locked| locked == previous)
            && statuses
                .get(&previous)
                .is_some_and(ProviderStatus::available)
            && decision
                .scores
                .iter()
                .find(|score| score.provider == previous)
                .is_none_or(|score| score.eligible())
        {
            decision.lead = previous;
            decision.reason = format!("continuing the conversation with {previous}");
        }
        Ok(decision)
    }

    /// Spends one request with the lead provider.
    ///
    /// The prompt is not the caller's to choose: [`Conversation::continue_with`]
    /// decides whether this provider is resumed or told the conversation, and it
    /// answers differently for the provider that has been serving the chat and
    /// for one that has just taken it over.
    async fn attempt(
        &self,
        conversation: &Conversation,
        request: &ChatRequest<'_>,
        decision: &RouteDecision,
        trusted: bool,
    ) -> Result<Attempt<'_>> {
        let model = self
            .catalog
            .resolve(&conversation.selection, decision.lead)?;
        let input = request.input;
        let progress = &request.progress;
        let mut continuation = conversation.continue_with(decision.lead, input);
        if !request.images.is_empty() && !continuation.images.is_empty() {
            let first = continuation.images.len() + 1;
            let last = continuation.images.len() + request.images.len();
            continuation.prompt.push_str(&format!("\nImages attached to the current user message: image blocks {first} through {last}, in order."));
        }
        continuation.images.extend_from_slice(request.images);
        for image in &continuation.images {
            image.bytes()?;
        }
        notify(
            progress,
            ChatProgress::RunStarting {
                role: RunRole::Primary,
                provider: decision.lead,
                model: identity(&model),
                reviewer: decision.reviewer,
            },
        );
        let adapter = self
            .adapters
            .get(&decision.lead)
            .context("primary adapter missing")?;
        let session_id = self
            .store
            .create_session(input, decision.lead, decision.reviewer)?;
        let mut session = SessionLifecycle::new(&self.store, session_id);
        let mut narration = narrate(progress, RunRole::Primary, decision.lead);
        let output = adapter
            .execute(
                RunRequest::new(&continuation.prompt, &conversation.cwd)
                    .images(&continuation.images)
                    .model(Some(&model.id))
                    .resume(continuation.resume.as_deref())
                    .trusted(trusted)
                    .approval(conversation.approval)
                    .interactions(request.interactions.clone()),
                narration.sink.take(),
            )
            .await;
        let run = narration.finish().await;
        notify(
            progress,
            ChatProgress::RunFinished {
                role: RunRole::Primary,
                success: output.as_ref().is_ok_and(|output| output.success),
            },
        );
        match output {
            Ok(output) if output.success => Ok(Attempt::Answered {
                output,
                model,
                session,
            }),
            Ok(output) => {
                session.finish(SessionStatus::Failed)?;
                match limits::exhausted(&output) {
                    Some(exhaustion) => Ok(Attempt::Exhausted {
                        exhaustion,
                        output,
                        run: Box::new(run),
                    }),
                    None => bail!(
                        "{} exited with {:?}:\n\n{}",
                        decision.lead,
                        output.exit_code,
                        output.failure_text()
                    ),
                }
            }
            Err(error) => {
                let _ = session.finish(SessionStatus::Failed);
                Err(error)
            }
        }
    }

    /// Puts an exhausted provider in cooldown and works out who takes the turn
    /// over. Fails only when nobody can: a conversation that cannot be continued
    /// by anyone is the one case where the user has to be told rather than
    /// quietly served by someone else.
    async fn hand_over(
        &self,
        conversation: &Conversation,
        input: &str,
        has_images: bool,
        exhaustion: Exhaustion,
        output: AgentOutput,
    ) -> Result<Failover> {
        let resumes_at = self.begin_cooldown(&exhaustion);
        // A provider the user locked is a decision, not a suggestion. Routing
        // around it would be Ducky quietly spending a different subscription
        // than the one it was told to spend, so the lock is reported and the
        // user decides.
        if conversation.selection.provider() == Some(exhaustion.provider) {
            let advice = if conversation.native_origin.is_some() {
                "Wait for this provider's quota to reset, or use /new to start a separate conversation with another provider."
            } else {
                "Run /use auto to let Ducky continue this conversation with another provider."
            };
            bail!(
                "{} is out of quota, and it is the provider you locked.\n{}\n{advice}",
                exhaustion.provider,
                exhaustion.reason,
            );
        }
        let statuses = self.statuses().await;
        let successor = self.decide_images(conversation, input, has_images, &statuses).map_err(|_| {
            anyhow::anyhow!(
                "{} is out of quota ({}), and no other provider can take the conversation over.\n\n{}",
                exhaustion.provider,
                exhaustion.reason,
                output.failure_text()
            )
        })?;
        Ok(Failover {
            from: exhaustion.provider,
            to: successor.lead,
            reason: exhaustion.reason,
            resumes_at: Some(resumes_at),
        })
    }

    /// The user's answer about this conversation's directory, as a provider
    /// needs it.
    ///
    /// A provider that needs the directory vouched for raises a question the
    /// user answers, not an exit code they have to decode afterwards. The answer
    /// is looked up for the conversation's [`trust root`](Conversation::trust_root)
    /// — a session worktree is covered by the directory it was made from — while
    /// the provider's own need is judged where it will actually run.
    fn vouched_for(&self, provider: ProviderId, conversation: &Conversation) -> Result<bool> {
        let cwd = conversation.cwd.as_path();
        let trust = self.directory_trust(conversation.trust_root());
        if trust == Some(Trust::Trusted) {
            return Ok(true);
        }
        match (self.trust_request(provider, cwd), trust) {
            // Unanswered, or refused and this provider cannot work without it.
            // Either way the request carries the whole question, and the UI knows
            // from the recorded answer whether to ask it or report the refusal.
            (Some(request), None) => Err(request.into()),
            (Some(request), Some(Trust::Untrusted))
                if matches!(
                    request.need,
                    preflight::TrustNeed::Refuses | preflight::TrustNeed::Workspace
                ) =>
            {
                Err(request.into())
            }
            _ => Ok(trust == Some(Trust::Trusted)),
        }
    }

    async fn review(
        &self,
        decision: &RouteDecision,
        input: &str,
        images: &[ImageAttachment],
        cwd: &Path,
        trusted: bool,
        progress: &Option<mpsc::UnboundedSender<ChatProgress>>,
    ) -> (Option<AgentOutput>, Option<ResolvedModel>) {
        match self
            .try_review(decision, input, images, cwd, trusted, progress)
            .await
        {
            Ok(review) => review,
            Err(error) => {
                let Some(provider) = decision.reviewer else {
                    return (None, None);
                };
                let output = failed_review(provider, error, progress);
                notify(
                    progress,
                    ChatProgress::RunFinished {
                        role: RunRole::Reviewer,
                        success: false,
                    },
                );
                (Some(output), None)
            }
        }
    }

    async fn try_review(
        &self,
        decision: &RouteDecision,
        input: &str,
        images: &[ImageAttachment],
        cwd: &Path,
        trusted: bool,
        progress: &Option<mpsc::UnboundedSender<ChatProgress>>,
    ) -> Result<(Option<AgentOutput>, Option<ResolvedModel>)> {
        // A reviewer is an enhancement, so one that cannot run here is dropped
        // rather than failing a primary run that is otherwise fine.
        let reviewer = decision.reviewer.filter(|reviewer| {
            trusted
                || preflight::trust_need(*reviewer, cwd, &self.homes)
                    != Some(preflight::TrustNeed::Refuses)
        });
        let Some(provider) = reviewer else {
            notify(progress, ChatProgress::ReviewerSkipped);
            return Ok((None, None));
        };
        let selection = SelectionMode::Provider {
            provider,
            tier: ModelTier::Fast,
        };
        let model = self.catalog.resolve(&selection, provider)?;
        notify(
            progress,
            ChatProgress::RunStarting {
                role: RunRole::Reviewer,
                provider,
                model: identity(&model),
                reviewer: None,
            },
        );
        let review_prompt = format!(
            "Act as an independent reviewer. Do not modify files. Review the primary agent's work for: {input}\nReport only concrete correctness, security, and testing issues."
        );
        let Some(adapter) = self.adapters.get(&provider) else {
            bail!(
                "{provider} was routed to review this work, but it is not configured, so it cannot be run.\nRun `ducky doctor` to see what this machine has."
            );
        };
        // The reviewer does not inherit the turn's approval mode. It was asked to
        // critique without touching anything, so autonomy it has no use for is
        // autonomy worth not granting — and plan mode is what it already does.
        let mut narration = narrate(progress, RunRole::Reviewer, provider);
        let output = adapter
            .execute(
                RunRequest::new(&review_prompt, cwd)
                    .images(images)
                    .review(true)
                    .approval(crate::provider::approval::ApprovalMode::Plan)
                    .model(Some(&model.id))
                    .trusted(trusted),
                narration.sink.take(),
            )
            .await;
        narration.finish().await;
        let output = match output {
            Ok(output) => output,
            Err(error) => failed_review(provider, error, progress),
        };
        notify(
            progress,
            ChatProgress::RunFinished {
                role: RunRole::Reviewer,
                success: output.success,
            },
        );
        Ok((Some(output), Some(model)))
    }

    pub fn resume_session(
        &self,
        provider: ProviderId,
        session_id: &str,
        model_id: &str,
        model_name: &str,
        cli_version: Option<&str>,
    ) -> Result<NativeSessionSpec> {
        anyhow::ensure!(
            provider != ProviderId::Cursor,
            "Cursor ACP sessions cannot currently be opened by Cursor's native CLI because it uses a separate session store. Continue this session in Ducky."
        );
        if session_id.trim().is_empty() {
            bail!("{provider} did not report a resumable session identifier");
        }
        let config = self
            .config
            .providers
            .get(&provider)
            .context("provider configuration missing")?;
        let args = native_resume_args(provider, session_id, cli_version);
        Ok(NativeSessionSpec {
            provider,
            model: ResolvedModel {
                provider,
                id: model_id.into(),
                display_name: model_name.into(),
                tier: None,
                confidence: None,
            },
            command: config.command.clone(),
            args,
            environment: Vec::new(),
            workspace_consent: None,
        })
    }

    /// `ducky run`: one task, headless. `trust` is `--trust`, the user vouching
    /// for the directory up front for any provider that needs it; without it a
    /// provider's trust question is put on the terminal, and a run with no
    /// terminal declines it. `--yes` does not stand in for it — see
    /// [`crate::confirm`].
    pub async fn run(
        &self,
        prompt: &str,
        forced: Option<ProviderId>,
        cwd: &Path,
        trust: bool,
    ) -> Result<RunResult> {
        anyhow::ensure!(!prompt.trim().is_empty(), "task must not be empty");
        anyhow::ensure!(
            cwd.is_dir(),
            "project path is not a directory: {}",
            cwd.display()
        );
        let statuses = self.statuses().await;
        let selection = forced.map_or(SelectionMode::default(), |provider| {
            SelectionMode::Provider {
                provider,
                tier: ModelTier::Balanced,
            }
        });
        let policy = self.provider_policy();
        let quota = self.quota_snapshot();
        let decision = route(
            &self.config,
            &statuses,
            &RouteRequest::new(prompt, &selection, &self.catalog, &quota, &policy),
        )
        .context("no provider satisfies the routing policy and is currently available")?;
        self.confirm.approve_launch(&format!(
            "Lead: {}\nReviewer: {}\nReason: {}",
            decision.lead,
            decision
                .reviewer
                .map(|p| p.to_string())
                .unwrap_or_else(|| "none".into()),
            decision.reason
        ))?;
        let session_id = self
            .store
            .create_session(prompt, decision.lead, decision.reviewer)?;
        let result = self
            .execute(&session_id, prompt, decision.clone(), cwd, trust)
            .await;
        if result.is_err() {
            let _ = self
                .store
                .finish_session(&session_id, SessionStatus::Failed);
        }
        result
    }
    async fn execute(
        &self,
        session_id: &str,
        prompt: &str,
        decision: RouteDecision,
        cwd: &Path,
        trust: bool,
    ) -> Result<RunResult> {
        let manager = WorktreeManager::discover(cwd).await?;
        let (lead_dir, lead_branch) = if let Some(ref manager) = manager {
            let (path, branch) = manager.create("lead").await?;
            eprintln!("Lead worktree: {} ({branch})", path.display());
            (path, Some(branch))
        } else {
            (cwd.to_path_buf(), None)
        };
        if self.directory_trust(cwd) == Some(Trust::Untrusted)
            || self.directory_trust(&lead_dir) == Some(Trust::Untrusted)
        {
            bail!(
                "{}",
                self.trust_request(decision.lead, cwd)
                    .unwrap_or_else(|| preflight::workspace_request(cwd))
                    .declined()
            );
        }
        let trusted = if self.directory_trust(cwd) == Some(Trust::Trusted)
            || self.directory_trust(&lead_dir) == Some(Trust::Trusted)
        {
            true
        } else if let Some(request) = self.trust_request(decision.lead, &lead_dir) {
            let approved = self.confirm.approve_trust(&request, trust)?;
            if !approved
                && matches!(
                    request.need,
                    preflight::TrustNeed::Refuses | preflight::TrustNeed::Workspace
                )
            {
                bail!("{}", request.declined());
            }
            approved
        } else {
            false
        };
        let lead = self
            .adapters
            .get(&decision.lead)
            .context("lead adapter missing")?
            .execute(RunRequest::new(prompt, &lead_dir).trusted(trusted), None)
            .await?;
        print_output(&lead);
        if !lead.success {
            // `failure_text` and not the answer stream: a provider explains a
            // refusal on stderr and produces no answer, so the reason is missing
            // from exactly the run that needs it explained.
            bail!(
                "{} exited with {:?}:\n\n{}",
                decision.lead,
                lead.exit_code,
                lead.failure_text()
            );
        }
        let (review, _) = self
            .review(&decision, prompt, &[], &lead_dir, trusted, &None)
            .await;
        if let Some(output) = &review {
            if output.success {
                print_output(output);
            } else {
                eprintln!(
                    "Reviewer {} failed:\n{}\nThe primary result is retained.",
                    output.provider,
                    output.failure_text()
                );
            }
        }
        let mut integrated = false;
        // The worktree stays only while it is the sole copy of something: work
        // the user declined to apply. Applied work is in the checkout, and no
        // work is nothing to keep — either way a worktree and a branch left
        // behind would be one more of each on every run.
        let mut kept = None;
        if let (Some(manager), Some(branch)) = (&manager, &lead_branch) {
            let diff = manager.diff(&lead_dir).await?;
            if diff.trim().is_empty() {
                manager.remove(&lead_dir, branch).await?;
            } else {
                let summary = format!(
                    "Worktree {} produced {} diff lines.",
                    lead_dir.display(),
                    diff.lines().count()
                );
                if self.confirm.approve_integration(&summary)? {
                    manager.apply_to_primary(&diff).await?;
                    integrated = true;
                    eprintln!("Changes applied to the primary checkout.");
                    manager.remove(&lead_dir, branch).await?;
                } else {
                    eprintln!(
                        "Changes remain isolated at {} on {branch}.",
                        lead_dir.display()
                    );
                    kept = Some(lead_dir.clone());
                }
            }
        }
        self.store
            .finish_session(session_id, SessionStatus::Complete)?;
        Ok(RunResult {
            session_id: session_id.into(),
            decision,
            lead,
            review,
            worktree: kept,
            integrated,
        })
    }
    pub fn recent_sessions(&self) -> Result<Vec<SessionRecord>> {
        self.store.recent_sessions(20)
    }

    /// Local, all-time activity totals for the interactive Stats panel.
    pub fn statistics(&self) -> Result<DuckyStatistics> {
        self.store.statistics()
    }

    /// Writes a conversation down, so that closing Ducky is not losing it.
    pub fn save_conversation(&self, conversation: &Conversation) -> Result<()> {
        self.store.save_conversation(conversation)
    }

    /// The conversations Ducky can pick back up. `cwd` is `None` for every
    /// directory.
    pub fn recent_conversations(
        &self,
        cwd: Option<&Path>,
        limit: usize,
    ) -> Result<Vec<ConversationSummary>> {
        self.store.recent_conversations(cwd, limit)
    }

    pub fn load_conversation(&self, id: &str) -> Result<Conversation> {
        self.store.load_conversation(id)
    }

    /// Forgets a stored conversation that never became one. See
    /// [`Store::delete_conversation`].
    pub fn forget_conversation(&self, id: &str) -> Result<()> {
        self.store.delete_conversation(id)
    }
}

fn native_resume_args(
    provider: ProviderId,
    session_id: &str,
    cli_version: Option<&str>,
) -> Vec<String> {
    match provider {
        ProviderId::OpenCode => vec!["--standalone".into(), "--session".into(), session_id.into()],
        ProviderId::Claude | ProviderId::Mistral | ProviderId::Cursor => {
            vec!["--resume".into(), session_id.into()]
        }
        ProviderId::Codex => {
            let mut args = vec!["resume".into(), session_id.into()];
            // Since 0.156 the native CLI defaults to a shared daemon, whose
            // writer survives closing its TUI. Ducky uses an owned app-server
            // per turn, so the native handoff must own its server as well.
            // https://github.com/openai/codex/releases/tag/rust-v0.156.0
            if cli_version
                .and_then(Version::parse)
                .is_some_and(|version| version >= Version::new(0, 156, 0))
            {
                args.push("--no-daemon".into());
            }
            args
        }
    }
}

fn failed_review(
    provider: ProviderId,
    error: anyhow::Error,
    progress: &Option<mpsc::UnboundedSender<ChatProgress>>,
) -> AgentOutput {
    // Review is a separate opinion; its failure cannot undo completed work.
    let reason = format!("Review failed: {error:#}");
    notify(
        progress,
        ChatProgress::Event {
            role: RunRole::Reviewer,
            event: RunEvent::Text {
                path: Default::default(),
                chunk: reason.clone(),
            },
        },
    );
    notify(
        progress,
        ChatProgress::Event {
            role: RunRole::Reviewer,
            event: RunEvent::Finished {
                success: false,
                exit_code: None,
            },
        },
    );
    AgentOutput {
        provider,
        events: vec![crate::provider::AgentEvent::Stderr(reason)],
        success: false,
        exit_code: None,
    }
}

fn notify(progress: &Option<mpsc::UnboundedSender<ChatProgress>>, event: ChatProgress) {
    if let Some(progress) = progress {
        let _ = progress.send(event);
    }
}

fn identity(model: &ResolvedModel) -> ModelIdentity {
    ModelIdentity {
        id: model.id.clone(),
        display_name: model.display_name.clone(),
    }
}

/// The normalized stream both narrates the attempt and preserves its partial
/// context for a successor. Awaiting its drain also ensures a final event never
/// races the orchestrator's RunFinished backstop.
struct Narration {
    sink: Option<EventSink>,
    task: Option<JoinHandle<AgentRun>>,
    provider: ProviderId,
    role: RunRole,
}

impl Narration {
    async fn finish(mut self) -> AgentRun {
        self.sink.take();
        match self.task.take() {
            Some(task) => task
                .await
                .unwrap_or_else(|_| AgentRun::new(self.role, self.provider, None)),
            None => AgentRun::new(self.role, self.provider, None),
        }
    }
}

impl Drop for Narration {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn narrate(
    progress: &Option<mpsc::UnboundedSender<ChatProgress>>,
    role: RunRole,
    provider: ProviderId,
) -> Narration {
    let progress = progress.clone();
    let (sink, mut events) = mpsc::unbounded_channel::<RunEvent>();
    let task = tokio::spawn(async move {
        let mut run = AgentRun::new(role, provider, None);
        while let Some(event) = events.recv().await {
            run.apply(event.clone());
            if let Some(progress) = &progress {
                let _ = progress.send(ChatProgress::Event { role, event });
            }
        }
        run
    });
    Narration {
        sink: Some(sink),
        task: Some(task),
        provider,
        role,
    }
}

/// One [`CommandAdapter`] per configured provider, each told where its provider
/// lives.
fn command_adapters(
    config: &Config,
    homes: &ProviderHomes,
) -> BTreeMap<ProviderId, Arc<dyn AgentAdapter>> {
    config
        .providers
        .iter()
        .map(|(id, provider)| {
            (
                *id,
                Arc::new(CommandAdapter::new(*id, provider.clone()).with_homes(homes))
                    as Arc<dyn AgentAdapter>,
            )
        })
        .collect()
}

/// Keeps a probe's answer for [`STATUS_CACHE_TTL`] — unless a provider could not
/// be asked. A timeout or a launch error is a fact about that moment, not about
/// the machine, and remembering it would keep a provider out of routing for a
/// minute over a hiccup; those are asked again next time, as they always were.
fn remember_statuses(
    cache: &Mutex<Option<ProbedStatuses>>,
    statuses: &BTreeMap<ProviderId, ProviderStatus>,
) {
    if statuses.values().any(|status| status.last_error.is_some()) {
        return;
    }
    *cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ProbedStatuses {
        at: Instant::now(),
        statuses: statuses.clone(),
    });
}

async fn probe_statuses(
    adapters: BTreeMap<ProviderId, Arc<dyn AgentAdapter>>,
    status_timeout: Duration,
) -> BTreeMap<ProviderId, ProviderStatus> {
    let mut tasks = JoinSet::new();
    for (id, adapter) in adapters {
        tasks.spawn(async move {
            let status = timeout(status_timeout, adapter.status()).await;
            let status = status.unwrap_or_else(|_| ProviderStatus {
                id,
                enabled: true,
                installed: false,
                version: None,
                quota: crate::provider::QuotaKnowledge::Unknown,
                cooldown_until: None,
                last_error: Some("status check timed out".into()),
            });
            (id, status)
        });
    }
    let mut result = BTreeMap::new();
    while let Some(joined) = tasks.join_next().await {
        if let Ok((id, status)) = joined {
            result.insert(id, status);
        }
    }
    result
}
fn print_output(output: &AgentOutput) {
    eprintln!("\n--- {} ---", output.provider);
    let text = output.display_text(false);
    if !text.is_empty() {
        println!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        agent::event::RunEvent,
        agent::tree::AgentRun,
        provider::{AgentEvent, QuotaKnowledge},
        session::Turn,
    };

    fn orchestrator() -> (tempfile::TempDir, Orchestrator) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open_at(temp.path().join("test.db")).unwrap();
        (
            temp,
            Orchestrator::with_store(Config::default(), true, store),
        )
    }

    /// A provider that answers without being installed, spawned, or paid for.
    ///
    /// `tests/failover_integration.rs` fakes a provider the other way — a shell
    /// script on disk — because it is proving that Ducky drives a real child
    /// process correctly. That is the right tool there and the wrong one here:
    /// these tests are about which provider Ducky *chooses* and what it says
    /// when it cannot choose, and a subprocess would only add a way to fail.
    struct FakeProvider {
        id: ProviderId,
        answer: String,
        /// Every prompt this provider was handed, in order. What a reviewer is
        /// asked is part of the contract — it must be told not to touch
        /// anything — and it is invisible from the outside otherwise.
        seen: Arc<Mutex<Vec<String>>>,
        seen_images: Arc<Mutex<Vec<Vec<ImageAttachment>>>>,
        seen_trusted: Arc<Mutex<Vec<bool>>>,
        /// How many times this provider was asked what it is. Each probe of a
        /// real CLI is a process, so routing is expected to remember the answer.
        probes: std::sync::atomic::AtomicUsize,
        failure: Option<String>,
    }

    impl FakeProvider {
        fn new(id: ProviderId, answer: &str) -> Arc<Self> {
            Arc::new(Self {
                id,
                answer: answer.to_owned(),
                seen: Arc::new(Mutex::new(Vec::new())),
                seen_images: Arc::new(Mutex::new(Vec::new())),
                seen_trusted: Arc::new(Mutex::new(Vec::new())),
                probes: std::sync::atomic::AtomicUsize::new(0),
                failure: None,
            })
        }

        fn failing(id: ProviderId, reason: &str) -> Arc<Self> {
            Arc::new(Self {
                id,
                answer: String::new(),
                seen: Arc::new(Mutex::new(Vec::new())),
                seen_images: Arc::new(Mutex::new(Vec::new())),
                seen_trusted: Arc::new(Mutex::new(Vec::new())),
                probes: std::sync::atomic::AtomicUsize::new(0),
                failure: Some(reason.into()),
            })
        }

        fn prompts(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }

        fn trusted(&self) -> Vec<bool> {
            self.seen_trusted.lock().unwrap().clone()
        }

        fn probes(&self) -> usize {
            self.probes.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl AgentAdapter for FakeProvider {
        fn id(&self) -> ProviderId {
            self.id
        }

        async fn status(&self) -> ProviderStatus {
            self.probes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ProviderStatus {
                id: self.id,
                enabled: true,
                installed: true,
                version: Some(crate::provider::doctor::minimum_version(self.id).to_string()),
                quota: QuotaKnowledge::Unknown,
                cooldown_until: None,
                last_error: None,
            }
        }

        async fn execute(
            &self,
            request: RunRequest<'_>,
            _events: Option<EventSink>,
        ) -> Result<AgentOutput> {
            if request.review {
                assert_eq!(
                    request.approval,
                    crate::provider::approval::ApprovalMode::Plan
                );
            }
            self.seen.lock().unwrap().push(request.prompt.to_owned());
            self.seen_images
                .lock()
                .unwrap()
                .push(request.images.to_vec());
            self.seen_trusted.lock().unwrap().push(request.trusted);
            if let Some(reason) = &self.failure {
                bail!("{reason}");
            }
            Ok(AgentOutput {
                provider: self.id,
                events: vec![AgentEvent::Text(self.answer.clone())],
                success: true,
                exit_code: Some(0),
            })
        }
    }

    fn adapters(providers: Vec<Arc<FakeProvider>>) -> BTreeMap<ProviderId, Arc<dyn AgentAdapter>> {
        providers
            .into_iter()
            .map(|provider| (provider.id(), provider as Arc<dyn AgentAdapter>))
            .collect()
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

    fn answered_by(provider: ProviderId) -> Conversation {
        let mut conversation = Conversation::new(PathBuf::from("/work/app"));
        let mut run = AgentRun::new(RunRole::Primary, provider, None);
        run.apply(RunEvent::Started {
            session_id: Some(format!("{provider}-1")),
            model: None,
        });
        conversation.record(Turn::new("fix the parser".into(), vec![run]));
        conversation
    }

    /// Asking a CLI what it is costs a process, and the answer does not change
    /// between one turn and the next. Routing remembers it; the panel's own
    /// refresh always asks, and what it learns is what the next turn routes by.
    #[tokio::test]
    async fn provider_statuses_are_probed_once_and_reused_by_the_turns_that_follow() {
        let temp = tempfile::tempdir().unwrap();
        let claude = FakeProvider::new(ProviderId::Claude, "ok");
        let orchestrator = Orchestrator::with_store(
            Config::default(),
            true,
            Store::open_at(temp.path().join("test.db")).unwrap(),
        )
        .without_native_usage()
        .with_adapters(adapters(vec![claude.clone()]));

        orchestrator.statuses().await;
        orchestrator.statuses().await;
        assert_eq!(
            claude.probes(),
            1,
            "routing asked the CLI again for an answer it had"
        );

        // The panel's refresh is a deliberate "ask again", and routing reuses it.
        orchestrator.spawn_statuses().await.unwrap();
        assert_eq!(claude.probes(), 2);
        orchestrator.statuses().await;
        assert_eq!(
            claude.probes(),
            2,
            "a turn re-asked what the refresh had just learned"
        );

        // A cooldown is laid over the remembered answer, not lost to it.
        orchestrator.begin_cooldown(&Exhaustion {
            provider: ProviderId::Claude,
            reason: "out of quota".into(),
            resets_at: None,
        });
        let statuses = orchestrator.statuses().await;
        assert!(
            !statuses[&ProviderId::Claude].available(),
            "a provider in cooldown read as available from the cache"
        );
        assert_eq!(claude.probes(), 2);
    }

    #[tokio::test]
    async fn restored_provider_conflict_is_rejected_before_a_request() {
        let temp = tempfile::tempdir().unwrap();
        let claude = FakeProvider::new(ProviderId::Claude, "must not run");
        let mistral = FakeProvider::new(ProviderId::Mistral, "must not run");
        let orchestrator = Orchestrator::with_store(
            Config::default(),
            true,
            Store::open_at(temp.path().join("test.db")).unwrap(),
        )
        .without_native_usage()
        .with_adapters(adapters(vec![claude.clone(), mistral.clone()]));
        let mut conversation = answered_by(ProviderId::Mistral);
        conversation.native_origin = Some(crate::session::NativeOrigin {
            provider: ProviderId::Mistral,
            session_id: "mistral-1".into(),
        });
        conversation.selection = SelectionMode::Provider {
            provider: ProviderId::Claude,
            tier: ModelTier::Balanced,
        };
        let Err(error) = orchestrator
            .chat(ChatRequest {
                conversation: &conversation,
                input: "continue this restored chat",
                images: &[],
                progress: None,
                interactions: None,
            })
            .await
        else {
            panic!("a conflicting provider must never serve the restored chat");
        };
        assert!(error.to_string().contains("belongs to mistral"));
        assert!(claude.prompts().is_empty());
        assert!(mistral.prompts().is_empty());
    }

    #[tokio::test]
    async fn a_restore_with_a_lost_newer_native_identity_never_starts_a_fresh_request() {
        let temp = tempfile::tempdir().unwrap();
        let mistral = FakeProvider::new(ProviderId::Mistral, "must not run");
        let orchestrator = Orchestrator::with_store(
            Config::default(),
            true,
            Store::open_at(temp.path().join("test.db")).unwrap(),
        )
        .without_native_usage()
        .with_adapters(adapters(vec![mistral.clone()]));
        let mut conversation = answered_by(ProviderId::Mistral);
        conversation.native_origin = Some(crate::session::NativeOrigin {
            provider: ProviderId::Mistral,
            session_id: "older-native-origin".into(),
        });
        conversation.record(Turn::new(
            "later".into(),
            vec![AgentRun::restored(
                ProviderId::Mistral,
                "answer without a native ID".into(),
            )],
        ));
        let Err(error) = orchestrator
            .chat(ChatRequest::new(&conversation, "continue"))
            .await
        else {
            panic!("a native restore with an unavailable latest identity must not start over");
        };
        assert!(error.to_string().contains("cannot resume"));
        assert!(mistral.prompts().is_empty());
    }

    /// A conversation in a git-tracked directory, which is the ordinary case:
    /// no provider raises a trust question about one, so these tests are about
    /// routing rather than about trust.
    fn tracked() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join(".git/objects")).unwrap();
        std::fs::write(temp.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let cwd = temp.path().to_path_buf();
        (temp, cwd)
    }

    #[tokio::test]
    async fn image_inputs_reach_primary_and_reviewer_without_deduplicating() {
        let (_temp, cwd) = tracked();
        let path = cwd.join("clipboard.png");
        std::fs::write(&path, crate::provider::test_image()).unwrap();
        let image = ImageAttachment {
            path: path.clone(),
            media_type: "image/png".into(),
        };
        let images = vec![image.clone(), image];
        let claude = FakeProvider::new(ProviderId::Claude, "answer");
        let codex = FakeProvider::new(ProviderId::Codex, "review");
        let orchestrator = Orchestrator::with_store(
            Config::default(),
            true,
            Store::open_at(cwd.join("images.db")).unwrap(),
        )
        .with_adapters(adapters(vec![claude.clone(), codex.clone()]));
        let mut conversation = Conversation::new(cwd.clone());
        conversation.selection = SelectionMode::Provider {
            provider: ProviderId::Claude,
            tier: ModelTier::Balanced,
        };
        conversation.review = crate::routing::ReviewMode::Always;
        let result = orchestrator
            .chat(ChatRequest::new(&conversation, "what is here?").images(&images))
            .await
            .unwrap();
        assert_eq!(
            result.decision.task_kind,
            crate::routing::TaskKind::Multimodal
        );
        assert_eq!(*claude.seen_images.lock().unwrap(), vec![images.clone()]);
        assert_eq!(*codex.seen_images.lock().unwrap(), vec![images.clone()]);
        std::fs::remove_file(path).unwrap();
        let error = orchestrator
            .chat(ChatRequest::new(&conversation, "again").images(&images))
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("reading image attachment"));
        assert_eq!(
            claude.prompts().len(),
            1,
            "missing files must not spend another request"
        );
    }

    /// A reviewer is an enhancement, and one that cannot run here is dropped
    /// rather than failing a primary run that is otherwise fine. The rule is
    /// worth a test because the *failure* is invisible: the turn succeeds either
    /// way, and the only difference is whether the user was told the review they
    /// asked for did not happen.
    #[tokio::test]
    async fn a_turn_whose_reviewer_cannot_run_here_still_answers() {
        let (_temp, cwd) = tracked();
        let store = Store::open_at(cwd.join("test.db")).unwrap();
        let claude = FakeProvider::new(ProviderId::Claude, "the parser is fixed");

        let orchestrator = Orchestrator::with_store(Config::default(), true, store)
            // Only one provider exists, so nobody can review.
            .with_adapters(adapters(vec![claude.clone()]));

        let mut conversation = Conversation::new(cwd.clone());
        conversation.selection = SelectionMode::Provider {
            provider: ProviderId::Claude,
            tier: ModelTier::Balanced,
        };

        let (sender, mut progress) = mpsc::unbounded_channel();
        let result = orchestrator
            .chat(ChatRequest {
                conversation: &conversation,
                input: "review this for security holes",
                images: &[],
                progress: Some(sender),
                interactions: None,
            })
            .await
            .expect("a turn nobody can review is still a turn");

        assert_eq!(result.decision.lead, ProviderId::Claude);
        assert!(
            result
                .primary
                .display_text(false)
                .contains("parser is fixed"),
            "the primary answer was lost with the reviewer"
        );

        let mut narrated = Vec::new();
        while let Ok(event) = progress.try_recv() {
            narrated.push(event);
        }
        assert!(
            narrated.contains(&ChatProgress::ReviewerSkipped),
            "the review was dropped without telling the user: {narrated:?}"
        );
    }

    /// What a reviewer is *told* is the whole of what makes it a reviewer. It
    /// gets its own prompt — not the user's — and that prompt has to forbid
    /// touching anything, because nothing else does: the reviewer is a second
    /// full CLI with the same abilities as the first.
    #[tokio::test]
    async fn a_reviewer_is_told_to_critique_rather_than_to_do_the_work() {
        let (_temp, cwd) = tracked();
        let store = Store::open_at(cwd.join("test.db")).unwrap();
        let claude = FakeProvider::new(ProviderId::Claude, "done");
        let codex = FakeProvider::new(ProviderId::Codex, "looks fine");

        let orchestrator = Orchestrator::with_store(Config::default(), true, store)
            .with_adapters(adapters(vec![claude.clone(), codex.clone()]));

        let mut conversation = Conversation::new(cwd.clone());
        conversation.selection = SelectionMode::Provider {
            provider: ProviderId::Claude,
            tier: ModelTier::Balanced,
        };

        let result = orchestrator
            .chat(ChatRequest::new(
                &conversation,
                "audit this for security vulnerabilities",
            ))
            .await
            .expect("the turn is served");

        let Some(reviewer) = result.reviewer else {
            panic!("a security audit was not reviewed: {:?}", result.decision);
        };
        assert!(reviewer.display_text(false).contains("looks fine"));

        let asked = codex.prompts();
        assert_eq!(asked.len(), 1, "the reviewer ran once");
        assert!(
            asked[0].contains("Do not modify files"),
            "the reviewer was not told to keep its hands off: {}",
            asked[0]
        );
        assert!(
            asked[0].contains("audit this for security vulnerabilities"),
            "the reviewer was not told what it is reviewing: {}",
            asked[0]
        );
    }

    #[tokio::test]
    async fn a_reviewer_crash_preserves_the_successful_primary_answer() {
        let (_temp, cwd) = tracked();
        let store = Store::open_at(cwd.join("test.db")).unwrap();
        let claude = FakeProvider::new(ProviderId::Claude, "the fix is complete");
        let codex = FakeProvider::failing(ProviderId::Codex, "reviewer authentication expired");
        let orchestrator = Orchestrator::with_store(Config::default(), true, store)
            .with_adapters(adapters(vec![claude, codex]));
        let mut conversation = Conversation::new(cwd);
        conversation.selection = SelectionMode::Provider {
            provider: ProviderId::Claude,
            tier: ModelTier::Balanced,
        };
        let (sender, mut events) = mpsc::unbounded_channel();
        let result = orchestrator
            .chat(
                ChatRequest::new(&conversation, "audit this for security vulnerabilities")
                    .narrated(sender),
            )
            .await
            .expect("a reviewer crash must not discard completed primary work");
        assert_eq!(result.primary.display_text(false), "the fix is complete");
        let reviewer = result.reviewer.expect("the failed review must be reported");
        assert!(!reviewer.success);
        assert!(reviewer.failure_text().contains("authentication expired"));
        assert_eq!(
            orchestrator.store.recent_sessions(1).unwrap()[0].status,
            SessionStatus::Complete
        );
        let mut settled_failure = false;
        while let Ok(event) = events.try_recv() {
            if let ChatProgress::Event {
                role: RunRole::Reviewer,
                event: RunEvent::Finished { success: false, .. },
            } = event
            {
                settled_failure = true;
            }
        }
        assert!(settled_failure, "the failed review must stop spinning");

        let scripted = orchestrator
            .run(
                "audit this for security vulnerabilities",
                Some(ProviderId::Claude),
                &conversation.cwd,
                false,
            )
            .await
            .expect("scripted review failure must also retain the primary result");
        assert_eq!(scripted.lead.display_text(false), "the fix is complete");
        assert!(
            !scripted
                .review
                .expect("report failed scripted review")
                .success
        );
        assert!(
            orchestrator
                .store
                .recent_sessions(10)
                .unwrap()
                .iter()
                .all(|session| session.status == SessionStatus::Complete)
        );
    }

    /// The provider that has been serving the conversation keeps it, even when
    /// routing would have picked someone else for this prompt on its own.
    #[test]
    fn a_conversation_stays_with_the_provider_that_has_been_serving_it() {
        let (_temp, orchestrator) = orchestrator();
        let conversation = answered_by(ProviderId::Claude);

        let decision = orchestrator
            .decide(&conversation, "implement the fix", &statuses())
            .unwrap();

        assert_eq!(
            decision.lead,
            ProviderId::Claude,
            "an implementation prompt routes to codex on its own, but this \
             conversation is claude's"
        );
    }

    /// The feature, in one test: a provider that reports itself out of quota is
    /// put in cooldown, and the conversation moves to someone who has quota left.
    /// Nothing here mentions routing rules — the cooldown makes the provider
    /// unavailable, and every existing rule already refuses an unavailable one.
    #[tokio::test]
    async fn an_exhausted_provider_loses_the_conversation_to_one_with_quota_left() {
        let (_temp, orchestrator) = orchestrator();
        let conversation = answered_by(ProviderId::Claude);
        let exhaustion = limits::exhausted(&AgentOutput {
            provider: ProviderId::Claude,
            events: vec![AgentEvent::Stderr("Claude usage limit reached".into())],
            success: false,
            exit_code: Some(1),
        })
        .expect("claude said it is out of quota");

        orchestrator.begin_cooldown(&exhaustion);
        let mut statuses = statuses();
        for (id, status) in &mut statuses {
            status.cooldown_until = orchestrator.cooldowns().get(id).copied();
        }
        let decision = orchestrator
            .decide(&conversation, "implement the fix", &statuses)
            .unwrap();

        assert_ne!(
            decision.lead,
            ProviderId::Claude,
            "an exhausted provider must not be handed the next turn"
        );
        assert!(
            orchestrator.cooldowns().contains_key(&ProviderId::Claude),
            "the provider is left alone until its quota resets"
        );
        // And the provider taking over is told the conversation, because its own
        // session has never seen it.
        let continuation = conversation.continue_with(decision.lead, "implement the fix");
        assert!(
            !continuation.resumes(),
            "a provider that never served this conversation has nothing to resume"
        );
        assert!(continuation.prompt.contains("fix the parser"));
    }

    #[tokio::test]
    async fn exhausted_native_restore_advice_does_not_promise_a_provider_switch() {
        let (_temp, orchestrator) = orchestrator();
        let mut conversation = answered_by(ProviderId::Claude);
        conversation.selection = SelectionMode::Provider {
            provider: ProviderId::Claude,
            tier: ModelTier::Balanced,
        };
        conversation.native_origin = Some(crate::session::NativeOrigin {
            provider: ProviderId::Claude,
            session_id: "claude-1".into(),
        });
        let output = AgentOutput {
            provider: ProviderId::Claude,
            events: vec![AgentEvent::Stderr("Claude usage limit reached".into())],
            success: false,
            exit_code: Some(1),
        };
        let exhaustion = limits::exhausted(&output).unwrap();
        let Err(error) = orchestrator
            .hand_over(&conversation, "continue", false, exhaustion, output)
            .await
        else {
            panic!("native restore must retain its provider");
        };
        let advice = error.to_string();
        assert!(advice.contains("/new"));
        assert!(advice.contains("quota to reset"));
        assert!(!advice.contains("/use auto"));
    }

    #[test]
    fn native_resume_arguments_preserve_the_exact_session_id() {
        let id = "session-123";
        assert_eq!(
            native_resume_args(ProviderId::Claude, id, None),
            vec!["--resume", id]
        );
        assert_eq!(
            native_resume_args(ProviderId::Codex, id, Some("codex-cli 0.155.0")),
            vec!["resume", id]
        );
        assert_eq!(
            native_resume_args(ProviderId::Mistral, id, None),
            vec!["--resume", id]
        );
        assert_eq!(
            native_resume_args(ProviderId::OpenCode, id, Some("opencode v2.0.26")),
            vec!["--standalone", "--session", id]
        );
    }

    #[test]
    fn cursor_acp_handoff_never_opens_a_different_native_chat() {
        let (_temp, orchestrator) = orchestrator();
        let result = orchestrator.resume_session(
            ProviderId::Cursor,
            "exact-acp-id",
            "composer-2.5",
            "Composer 2.5",
            Some("2026.10.01-e373342"),
        );
        let Err(error) = result else {
            panic!("Cursor ACP cannot resume its store in native TUI");
        };
        assert!(error.to_string().contains("separate session store"));
    }

    #[test]
    fn modern_codex_handoff_owns_its_server_so_closing_releases_the_writer() {
        for version in ["codex-cli 0.156.0", "codex-cli 0.161.0"] {
            assert_eq!(
                native_resume_args(ProviderId::Codex, "thread-id", Some(version)),
                ["resume", "thread-id", "--no-daemon"]
            );
        }
        assert_eq!(
            native_resume_args(ProviderId::Codex, "thread-id", None),
            ["resume", "thread-id"]
        );
    }

    #[test]
    fn dropped_chat_session_is_marked_cancelled() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open_at(temp.path().join("orchestrator.db")).unwrap();
        let id = store
            .create_session("test", ProviderId::Claude, None)
            .unwrap();
        {
            let _session = SessionLifecycle::new(&store, id);
        }
        assert_eq!(
            store.recent_sessions(1).unwrap()[0].status,
            SessionStatus::Cancelled
        );
    }

    #[test]
    fn vouched_for_refuses_cursor_in_an_untrusted_directory() {
        let (temp, orchestrator) = orchestrator();
        let conversation = Conversation::new(temp.path().to_path_buf());
        orchestrator
            .answer_directory_trust(temp.path(), Trust::Untrusted, false)
            .unwrap();
        let error = orchestrator
            .vouched_for(ProviderId::Cursor, &conversation)
            .expect_err("Cursor requires workspace trust and must be refused when untrusted");
        let request = error
            .downcast_ref::<preflight::TrustRequest>()
            .expect("returns the TrustRequest");
        assert_eq!(request.provider, ProviderId::Cursor);
        assert_eq!(request.need, preflight::TrustNeed::Workspace);

        orchestrator
            .answer_directory_trust(temp.path(), Trust::Trusted, false)
            .unwrap();
        assert!(
            orchestrator
                .vouched_for(ProviderId::Cursor, &conversation)
                .unwrap()
        );
    }

    /// A session worktree is Ducky's own checkout of the directory the user
    /// vouched for, so that answer covers it — a turn in the worktree does not
    /// raise the question a second time, under a path the user never typed.
    #[test]
    fn a_session_worktree_is_covered_by_the_answer_for_the_directory_it_came_from() {
        let (temp, orchestrator) = orchestrator();
        let original = temp.path().join("project");
        let worktree = temp.path().join(".git/ducky-worktrees/abc/project");
        std::fs::create_dir_all(&original).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        let mut conversation = Conversation::new(worktree.clone());
        conversation.worktree = Some(crate::worktree::SessionWorktree {
            original_directory: original.clone(),
            path: worktree,
            branch: "ducky/abc".into(),
            base: String::new(),
        });
        assert!(
            orchestrator
                .vouched_for(ProviderId::Cursor, &conversation)
                .is_err(),
            "nothing has been answered yet"
        );
        orchestrator
            .answer_directory_trust(&original, Trust::Trusted, false)
            .unwrap();
        assert!(
            orchestrator
                .vouched_for(ProviderId::Cursor, &conversation)
                .unwrap(),
            "the answer for the original directory did not reach its worktree"
        );
    }

    #[tokio::test]
    async fn scripted_run_refuses_untrusted_directory_and_forwards_trust_to_lead_and_reviewer() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().to_path_buf();
        let store = Store::open_at(cwd.join("test.db")).unwrap();
        let codex = FakeProvider::new(ProviderId::Codex, "fixed");
        let claude = FakeProvider::new(ProviderId::Claude, "reviewed");
        let orchestrator = Orchestrator::with_store(Config::default(), true, store)
            .with_adapters(adapters(vec![codex.clone(), claude.clone()]));

        orchestrator
            .answer_directory_trust(&cwd, Trust::Untrusted, false)
            .unwrap();
        let error = orchestrator
            .run(
                "audit this for security vulnerabilities",
                Some(ProviderId::Codex),
                &cwd,
                false,
            )
            .await
            .err()
            .expect("an untrusted directory must be refused before running the provider");
        assert!(error.to_string().contains("will not run in this directory"));
        assert!(codex.prompts().is_empty());
        assert!(claude.prompts().is_empty());

        orchestrator
            .answer_directory_trust(&cwd, Trust::Trusted, false)
            .unwrap();
        let result = orchestrator
            .run(
                "audit this for security vulnerabilities",
                Some(ProviderId::Codex),
                &cwd,
                false,
            )
            .await
            .expect("trusted directory should run");
        assert_eq!(result.lead.display_text(false), "fixed");
        assert_eq!(codex.trusted(), vec![true]);
        assert_eq!(claude.trusted(), vec![true]);
    }
}
