use crate::{
    agent_tree::RunRole,
    config::Config,
    metadata::ModelIdentity,
    models::{ModelCatalog, ModelTier, ResolvedModel, SelectionMode},
    policy::PolicyEngine,
    preflight,
    provider::{
        AgentAdapter, AgentOutput, CommandAdapter, EventSink, ProviderId, ProviderStatus,
        RunRequest,
    },
    quota::ProviderMetadata,
    router::{RouteDecision, RouteRequest, route},
    routing_policy::{ProviderPolicy, QuotaSnapshot},
    run_event::RunEvent,
    store::Store,
    trust::{Trust, TrustStore},
    worktree::WorktreeManager,
};
use anyhow::{Context, Result, bail};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
};
use tokio::{
    process::Command,
    sync::mpsc,
    task::{JoinHandle, JoinSet},
    time::{Duration, timeout},
};

const UI_STATUS_TIMEOUT: Duration = Duration::from_secs(2);
const ROUTING_STATUS_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Orchestrator {
    config: Config,
    adapters: BTreeMap<ProviderId, Arc<dyn AgentAdapter>>,
    store: Store,
    policy: PolicyEngine,
    catalog: ModelCatalog,
    /// Routing inputs that change while Ducky runs: the quota the providers
    /// last reported, and a session override of the configured policy.
    routing: Mutex<RoutingState>,
    /// The directories the user has vouched for, and those they have refused.
    trust: Mutex<TrustStore>,
}

#[derive(Debug, Default)]
struct RoutingState {
    quota: QuotaSnapshot,
    policy_override: Option<ProviderPolicy>,
}
pub struct ChatResult {
    pub decision: RouteDecision,
    pub primary: AgentOutput,
    pub primary_model: ResolvedModel,
    pub reviewer: Option<AgentOutput>,
    pub reviewer_model: Option<ResolvedModel>,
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
    },
    ReviewerSkipped,
}

/// The provider-native conversation a prompt continues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeTarget {
    pub provider: ProviderId,
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeSessionSpec {
    pub provider: ProviderId,
    pub model: ResolvedModel,
    pub command: String,
    pub args: Vec<String>,
    pub environment: Vec<(String, String)>,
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

    fn finish(&mut self, status: &str) -> Result<()> {
        self.store.finish_session(&self.id, status)?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for SessionLifecycle<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.store.finish_session(&self.id, "cancelled");
        }
    }
}
pub struct RunResult {
    pub session_id: String,
    pub decision: RouteDecision,
    pub lead: AgentOutput,
    pub review: Option<AgentOutput>,
    pub worktree: Option<PathBuf>,
    pub integrated: bool,
}

impl Orchestrator {
    pub fn new(config: Config, assume_yes: bool) -> Result<Self> {
        let adapters = config
            .providers
            .iter()
            .map(|(id, p)| {
                (
                    *id,
                    Arc::new(CommandAdapter::new(*id, p.clone())) as Arc<dyn AgentAdapter>,
                )
            })
            .collect();
        Ok(Self {
            policy: PolicyEngine::new(config.policy.clone(), assume_yes),
            config,
            adapters,
            store: Store::open()?,
            catalog: ModelCatalog::default(),
            routing: Mutex::new(RoutingState::default()),
            trust: Mutex::new(TrustStore::load()),
        })
    }

    /// The user's answer for `cwd`, if they have given one.
    pub fn directory_trust(&self, cwd: &Path) -> Option<Trust> {
        self.trust_store().decision(cwd)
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

    fn routing_state(&self) -> std::sync::MutexGuard<'_, RoutingState> {
        self.routing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub fn catalog(&self) -> &ModelCatalog {
        &self.catalog
    }
    pub fn config(&self) -> &Config {
        &self.config
    }
    pub fn spawn_statuses(&self) -> JoinHandle<BTreeMap<ProviderId, ProviderStatus>> {
        let adapters = self.adapters.clone();
        tokio::spawn(async move { probe_statuses(adapters, UI_STATUS_TIMEOUT).await })
    }
    pub fn spawn_gemini_resume_support(&self) -> JoinHandle<Option<bool>> {
        let command = self
            .config
            .providers
            .get(&ProviderId::Gemini)
            .map(|provider| provider.command.clone());
        tokio::spawn(async move {
            let command = command?;
            let output = timeout(
                Duration::from_secs(5),
                Command::new(command)
                    .arg("--help")
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output(),
            )
            .await
            .ok()?
            .ok()?;
            if !output.status.success() {
                return None;
            }
            Some(resume_help_exposes_flag(&output.stdout, &output.stderr))
        })
    }
    pub async fn statuses(&self) -> BTreeMap<ProviderId, ProviderStatus> {
        let result = probe_statuses(self.adapters.clone(), ROUTING_STATUS_TIMEOUT).await;
        for status in result.values() {
            let _ = self.store.observe(status);
        }
        result
    }

    pub async fn chat_selected(
        &self,
        prompt: &str,
        selection: &SelectionMode,
        cwd: &Path,
        subagents: bool,
    ) -> Result<ChatResult> {
        self.chat_selected_with_progress(prompt, selection, cwd, subagents, None, None)
            .await
    }

    pub async fn chat_selected_with_progress(
        &self,
        prompt: &str,
        selection: &SelectionMode,
        cwd: &Path,
        subagents: bool,
        progress: Option<mpsc::UnboundedSender<ChatProgress>>,
        resume: Option<&ResumeTarget>,
    ) -> Result<ChatResult> {
        notify(&progress, ChatProgress::Routing);
        let statuses = self.statuses().await;
        let policy = self.provider_policy();
        let quota = self.quota_snapshot();
        let mut decision = route(
            &self.config,
            &statuses,
            &RouteRequest::new(prompt, selection, &self.catalog, &quota, &policy),
        )
        .context("no provider satisfies the routing policy and is currently available")?;
        if !subagents {
            decision.reviewer = None;
        }
        if let Some(target) = resume {
            // A continued turn belongs to the conversation it continues, so the
            // provider is pinned. A model lock on a different provider then
            // surfaces as a mismatch below rather than silently switching either
            // the model or the conversation.
            decision.lead = target.provider;
            decision.reason = format!("continuing the {} conversation", target.provider);
        }
        // Ask before spending anything. A provider that needs this directory
        // vouched for raises a question the user answers, not an exit code they
        // have to decode afterwards.
        let trust = self.directory_trust(cwd);
        match (preflight::request(decision.lead, cwd), trust) {
            // Unanswered, or refused and this provider cannot work without it.
            // Either way the request carries the whole question, and the UI knows
            // from the recorded answer whether to ask it or report the refusal.
            (Some(request), None) => return Err(request.into()),
            (Some(request), Some(Trust::Untrusted))
                if request.need == preflight::TrustNeed::Refuses =>
            {
                return Err(request.into());
            }
            _ => {}
        }
        let trusted = trust == Some(Trust::Trusted);
        // A reviewer is an enhancement, so one that cannot run here is dropped
        // rather than failing a primary run that is otherwise fine.
        if decision.reviewer.is_some_and(|reviewer| {
            !trusted && preflight::trust_need(reviewer, cwd) == Some(preflight::TrustNeed::Refuses)
        }) {
            decision.reviewer = None;
        }
        let primary_model = self.catalog.resolve(selection, decision.lead)?;
        notify(
            &progress,
            ChatProgress::RunStarting {
                role: RunRole::Primary,
                provider: decision.lead,
                model: identity(&primary_model),
                reviewer: decision.reviewer,
            },
        );
        let primary_adapter = self
            .adapters
            .get(&decision.lead)
            .context("primary adapter missing")?;
        let session_id = self
            .store
            .create_session(prompt, decision.lead, decision.reviewer)?;
        let mut session = SessionLifecycle::new(&self.store, session_id);
        let primary = primary_adapter
            .execute(
                RunRequest::new(prompt, cwd)
                    .model(Some(&primary_model.id))
                    .resume(resume.map(|target| target.session_id.as_str()))
                    .trusted(trusted),
                narrate(&progress, RunRole::Primary),
            )
            .await;
        let primary = match primary {
            Ok(output) if output.success => output,
            Ok(output) => {
                session.finish("failed")?;
                bail!(
                    "{} exited with {:?}:\n\n{}",
                    decision.lead,
                    output.exit_code,
                    output.failure_text()
                )
            }
            Err(error) => {
                let _ = session.finish("failed");
                return Err(error);
            }
        };
        notify(
            &progress,
            ChatProgress::RunFinished {
                role: RunRole::Primary,
            },
        );
        let (reviewer, reviewer_model) = if let Some(provider) = decision.reviewer {
            let selection = SelectionMode::Provider {
                provider,
                tier: ModelTier::Fast,
            };
            let model = match self.catalog.resolve(&selection, provider) {
                Ok(model) => model,
                Err(error) => {
                    let _ = session.finish("failed");
                    return Err(error.into());
                }
            };
            notify(
                &progress,
                ChatProgress::RunStarting {
                    role: RunRole::Reviewer,
                    provider,
                    model: identity(&model),
                    reviewer: None,
                },
            );
            let review_prompt = format!(
                "Act as an independent reviewer. Do not modify files. Review the primary agent's work for: {prompt}\nReport only concrete correctness, security, and testing issues."
            );
            let Some(reviewer_adapter) = self.adapters.get(&provider) else {
                let _ = session.finish("failed");
                bail!("reviewer adapter missing");
            };
            let output = reviewer_adapter
                .execute(
                    RunRequest::new(&review_prompt, cwd)
                        .review(true)
                        .model(Some(&model.id))
                        .trusted(trusted),
                    narrate(&progress, RunRole::Reviewer),
                )
                .await;
            let output = match output {
                Ok(output) => output,
                Err(error) => {
                    let _ = session.finish("failed");
                    return Err(error);
                }
            };
            notify(
                &progress,
                ChatProgress::RunFinished {
                    role: RunRole::Reviewer,
                },
            );
            (Some(output), Some(model))
        } else {
            notify(&progress, ChatProgress::ReviewerSkipped);
            (None, None)
        };
        session.finish("complete")?;
        Ok(ChatResult {
            decision,
            primary,
            primary_model,
            reviewer,
            reviewer_model,
        })
    }

    pub fn resume_session(
        &self,
        provider: ProviderId,
        session_id: &str,
        model_id: &str,
        model_name: &str,
    ) -> Result<NativeSessionSpec> {
        if session_id.trim().is_empty() {
            bail!("{provider} did not report a resumable session identifier");
        }
        let config = self
            .config
            .providers
            .get(&provider)
            .context("provider configuration missing")?;
        let args = native_resume_args(provider, session_id);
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
        })
    }

    pub async fn chat(
        &self,
        prompt: &str,
        forced: Option<ProviderId>,
        cwd: &Path,
    ) -> Result<(RouteDecision, AgentOutput)> {
        let selection = forced.map_or(
            SelectionMode::Auto {
                tier: ModelTier::Balanced,
            },
            |provider| SelectionMode::Provider {
                provider,
                tier: ModelTier::Balanced,
            },
        );
        let result = self.chat_selected(prompt, &selection, cwd, false).await?;
        Ok((result.decision, result.primary))
    }

    pub async fn run(
        &self,
        prompt: &str,
        forced: Option<ProviderId>,
        cwd: &Path,
    ) -> Result<RunResult> {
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
        self.policy.approve_launch(&format!(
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
            .execute(&session_id, prompt, decision.clone(), cwd)
            .await;
        if result.is_err() {
            let _ = self.store.finish_session(&session_id, "failed");
        }
        result
    }
    async fn execute(
        &self,
        session_id: &str,
        prompt: &str,
        decision: RouteDecision,
        cwd: &Path,
    ) -> Result<RunResult> {
        let manager = WorktreeManager::discover(cwd).await?;
        let (lead_dir, isolated) = if let Some(ref manager) = manager {
            let (path, branch) = manager.create("lead").await?;
            eprintln!("Lead worktree: {} ({branch})", path.display());
            (path, true)
        } else {
            (cwd.to_path_buf(), false)
        };
        let lead = self
            .adapters
            .get(&decision.lead)
            .context("lead adapter missing")?
            .run(prompt, &lead_dir, false)
            .await?;
        print_output(&lead);
        if !lead.success {
            bail!("{} exited with {:?}", decision.lead, lead.exit_code);
        }
        let review = if let Some(reviewer) = decision.reviewer {
            let review_prompt = format!(
                "Review the work for this task without modifying files: {prompt}\nReport correctness, security, and missing tests."
            );
            let output = self
                .adapters
                .get(&reviewer)
                .context("reviewer adapter missing")?
                .run(&review_prompt, &lead_dir, true)
                .await?;
            print_output(&output);
            Some(output)
        } else {
            None
        };
        let mut integrated = false;
        if let Some(ref manager) = manager {
            let diff = manager.diff(&lead_dir).await?;
            if !diff.trim().is_empty() {
                let summary = format!(
                    "Worktree {} produced {} diff lines.",
                    lead_dir.display(),
                    diff.lines().count()
                );
                if self.policy.approve_integration(&summary)? {
                    manager.apply_to_primary(&diff).await?;
                    integrated = true;
                    eprintln!("Changes applied to the primary checkout.");
                } else {
                    eprintln!("Changes remain isolated at {}.", lead_dir.display());
                }
            }
        }
        self.store.finish_session(session_id, "complete")?;
        Ok(RunResult {
            session_id: session_id.into(),
            decision,
            lead,
            review,
            worktree: isolated.then_some(lead_dir),
            integrated,
        })
    }
    pub fn recent_sessions(
        &self,
    ) -> Result<Vec<(String, String, String, chrono::DateTime<chrono::Utc>)>> {
        self.store.recent_sessions(20)
    }
}

fn native_resume_args(provider: ProviderId, session_id: &str) -> Vec<String> {
    match provider {
        ProviderId::Claude | ProviderId::Gemini | ProviderId::Mistral => {
            vec!["--resume".into(), session_id.into()]
        }
        ProviderId::Codex => vec!["resume".into(), session_id.into()],
    }
}

fn resume_help_exposes_flag(stdout: &[u8], stderr: &[u8]) -> bool {
    String::from_utf8_lossy(stdout).contains("--resume")
        || String::from_utf8_lossy(stderr).contains("--resume")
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

/// A sink that tags a provider's narration with the agent Ducky started it as,
/// and relays it to the UI. Returns `None` when nobody is watching, which tells
/// the adapter it can skip transcoding entirely.
fn narrate(
    progress: &Option<mpsc::UnboundedSender<ChatProgress>>,
    role: RunRole,
) -> Option<EventSink> {
    let progress = progress.clone()?;
    let (sink, mut events) = mpsc::unbounded_channel::<RunEvent>();
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            if progress.send(ChatProgress::Event { role, event }).is_err() {
                break;
            }
        }
    });
    Some(sink)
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

    #[test]
    fn native_resume_arguments_preserve_the_exact_session_id() {
        let id = "session-123";
        assert_eq!(
            native_resume_args(ProviderId::Claude, id),
            vec!["--resume", id]
        );
        assert_eq!(
            native_resume_args(ProviderId::Codex, id),
            vec!["resume", id]
        );
        assert_eq!(
            native_resume_args(ProviderId::Gemini, id),
            vec!["--resume", id]
        );
        assert_eq!(
            native_resume_args(ProviderId::Mistral, id),
            vec!["--resume", id]
        );
    }

    #[test]
    fn detects_gemini_resume_support_from_either_help_stream() {
        assert!(resume_help_exposes_flag(b"-r, --resume <session>", b""));
        assert!(resume_help_exposes_flag(b"", b"gemini --resume latest"));
        assert!(!resume_help_exposes_flag(b"gemini [options]", b""));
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
        assert_eq!(store.recent_sessions(1).unwrap()[0].2, "cancelled");
    }
}
