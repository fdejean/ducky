//! A coding-agent CLI, as a subprocess Ducky can run.
//!
//! [`CommandAdapter`] is the only thing that spawns a provider. It renders the
//! command line, streams the child's stdout through a [`crate::transcode`]
//! transcoder, and returns the raw event log the run is judged by.
//!
//! The submodules cover the rest of what a provider is: [`catalog`] which models
//! it offers, [`approval`] how much it may do without asking, [`limits`] how it
//! says it has run out of quota, [`metadata`] what it says it used, [`display`]
//! how its raw output reads, and [`handoff`] how to hand the terminal over to its
//! interactive CLI.

pub mod approval;
pub mod catalog;
mod display;
pub mod doctor;
pub mod handoff;
pub mod interactive;
pub mod limits;
pub mod metadata;
pub mod sandbox;

use crate::{
    agent::{event::RunEvent, interaction::InteractionResponse},
    config::ProviderConfig,
    provider::approval::ApprovalMode,
    transcode,
};
use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    fmt, fs,
    path::{Path, PathBuf},
    process::Stdio,
    str::FromStr,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::{Mutex as AsyncMutex, mpsc},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderId {
    Claude,
    Codex,
    Mistral,
    OpenCode,
    Cursor,
}
impl ProviderId {
    pub const ALL: [Self; 5] = [
        Self::Claude,
        Self::Codex,
        Self::Mistral,
        Self::OpenCode,
        Self::Cursor,
    ];

    /// The canonical name: what the user types, what `serde` writes, what the
    /// ledger stores. This is the only table of provider names in the crate —
    /// [`Display`](fmt::Display), [`FromStr`], and every completion list derive
    /// from it, so a new provider cannot be half-added.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Mistral => "mistral",
            Self::OpenCode => "opencode",
            Self::Cursor => "cursor",
        }
    }
}
impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
impl FromStr for ProviderId {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self> {
        let value = value.trim().to_ascii_lowercase();
        if let Some(id) = Self::ALL.into_iter().find(|id| id.as_str() == value) {
            return Ok(id);
        }
        // Aliases the canonical name does not cover. Mistral ships its CLI as `vibe`.
        match value.as_str() {
            "vibe" => Ok(Self::Mistral),
            _ => Err(anyhow!("unknown provider: {value}")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum QuotaKnowledge {
    Known { remaining: u64 },
    Estimated { remaining: u64 },
    Unknown,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderStatus {
    pub id: ProviderId,
    pub enabled: bool,
    pub installed: bool,
    pub version: Option<String>,
    pub quota: QuotaKnowledge,
    pub cooldown_until: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
}
impl ProviderStatus {
    pub fn supported(&self) -> bool {
        doctor::version_supported(self.id, self.version.as_deref())
    }

    pub fn available(&self) -> bool {
        self.enabled
            && self.installed
            && self.supported()
            && self.cooldown_until.is_none_or(|until| until <= Utc::now())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AgentEvent {
    Text(String),
    Json(serde_json::Value),
    Stderr(String),
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentOutput {
    pub provider: ProviderId,
    pub events: Vec<AgentEvent>,
    pub success: bool,
    pub exit_code: Option<i32>,
}

/// An image stored locally by Ducky and sent as structured provider input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageAttachment {
    pub path: PathBuf,
    pub media_type: String,
}

impl ImageAttachment {
    /// Read bounded local input before a provider request is spent.
    pub fn bytes(&self) -> Result<Vec<u8>> {
        use std::io::Read;
        let file = fs::File::open(&self.path)
            .with_context(|| format!("reading image attachment {}", self.path.display()))?;
        let mut bytes = Vec::new();
        file.take(5 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
        anyhow::ensure!(
            bytes.len() <= 5 * 1024 * 1024,
            "Image attachment exceeds 5 MiB: {}",
            self.path.display()
        );
        anyhow::ensure!(
            self.media_type == "image/png",
            "Unsupported image attachment type {}; paste a PNG image",
            self.media_type
        );
        let decoder = png::Decoder::new_with_limits(
            std::io::Cursor::new(&bytes),
            png::Limits {
                bytes: 32 * 1024 * 1024,
            },
        );
        let mut reader = decoder
            .read_info()
            .context("Invalid or unsupported PNG image attachment")?;
        let size = reader
            .output_buffer_size()
            .context("Image dimensions exceed supported limits")?;
        anyhow::ensure!(
            size <= 32 * 1024 * 1024,
            "Decoded image attachment exceeds 32 MiB"
        );
        let mut decoded = vec![0; size];
        reader
            .next_frame(&mut decoded)
            .context("Invalid or truncated PNG image attachment")?;
        Ok(bytes)
    }
}

#[cfg(test)]
#[test]
fn image_attachment_rejects_missing_wrong_type_and_oversized_files() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("image.png");
    let image = ImageAttachment {
        path: path.clone(),
        media_type: "image/png".into(),
    };
    assert!(image.bytes().is_err());
    fs::write(&path, b"pretending to be an image").unwrap();
    assert!(
        image
            .bytes()
            .unwrap_err()
            .to_string()
            .contains("Invalid or unsupported")
    );
    fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
    assert!(
        image.bytes().is_err(),
        "a PNG signature without image data is malformed"
    );
    fs::write(&path, vec![0; 5 * 1024 * 1024 + 1]).unwrap();
    assert!(
        image
            .bytes()
            .unwrap_err()
            .to_string()
            .contains("exceeds 5 MiB")
    );
}

#[cfg(test)]
pub(crate) fn test_image() -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[255, 0, 0, 255])
            .unwrap();
    }
    bytes
}

/// One provider invocation. `resume` continues an existing provider-native
/// conversation instead of starting a new one.
#[derive(Debug, Clone)]
pub struct RunRequest<'a> {
    pub prompt: &'a str,
    pub images: &'a [ImageAttachment],
    pub cwd: &'a Path,
    pub review: bool,
    pub model: Option<&'a str>,
    pub resume: Option<&'a str>,
    /// The user vouched for this directory. Only then will Ducky ask a provider
    /// to waive its own guard for it.
    pub trusted: bool,
    /// How much this turn may do without asking. The run is non-interactive, so
    /// this is the only chance the user gets to say.
    pub approval: ApprovalMode,
    pub interactions: Option<InteractionReceiver>,
}

impl<'a> RunRequest<'a> {
    pub fn new(prompt: &'a str, cwd: &'a Path) -> Self {
        Self {
            prompt,
            images: &[],
            cwd,
            review: false,
            model: None,
            resume: None,
            trusted: false,
            approval: ApprovalMode::default(),
            interactions: None,
        }
    }

    pub fn images(mut self, images: &'a [ImageAttachment]) -> Self {
        self.images = images;
        self
    }

    /// The user vouched for this directory, so the provider may waive its own
    /// guard for it. See [`crate::preflight`].
    pub fn trusted(mut self, trusted: bool) -> Self {
        self.trusted = trusted;
        self
    }

    /// Run this turn under `approval`. See [`crate::provider::approval`].
    pub fn approval(mut self, approval: ApprovalMode) -> Self {
        self.approval = approval;
        self
    }

    /// Gives the provider transport access to Ducky's typed responses.
    pub fn interactions(mut self, interactions: Option<InteractionReceiver>) -> Self {
        self.interactions = interactions;
        self
    }

    pub fn review(mut self, review: bool) -> Self {
        self.review = review;
        self
    }

    pub fn model(mut self, model: Option<&'a str>) -> Self {
        self.model = model;
        self
    }

    /// Continue the provider's own conversation `session_id`.
    pub fn resume(mut self, session_id: Option<&'a str>) -> Self {
        self.resume = session_id;
        self
    }

    /// The prompt as a provider is actually given it.
    ///
    /// Plan mode is a thing to be *told* as well as a thing to be enforced: the
    /// sandbox stops the provider from editing, but only the prompt tells it to
    /// plan instead of failing at the first write it attempts. That makes this
    /// the other half of [`approval::apply`], and it belongs here for the same
    /// reason `apply` belongs in `approval`: every way of starting a turn needs
    /// it, and each one used to assemble it itself.
    ///
    /// Four copies of a rule is four chances to drop it, and dropping it is
    /// silent — a Plan-mode turn whose prompt lost its preamble still refuses to
    /// write, so it does not fail. It just stops explaining itself, and starts
    /// arguing with a sandbox it was never told about.
    pub fn full_prompt(&self) -> String {
        match self.approval.preamble() {
            Some(preamble) => format!("{preamble}\n\n{}", self.prompt),
            None => self.prompt.to_owned(),
        }
    }
}

/// Where a run's narration goes while it is still running. A run with no sink
/// still completes and still returns its [`AgentOutput`]; it is simply not
/// watched, which is what the non-interactive `ducky run` wants.
pub type EventSink = mpsc::UnboundedSender<RunEvent>;

/// Responses from Ducky's interaction UI to the provider transport. An `Arc`
/// keeps the mailbox alive when a turn fails over to another provider.
pub type InteractionReceiver = Arc<AsyncMutex<mpsc::UnboundedReceiver<InteractionResponse>>>;

/// A coding-agent CLI Ducky can run.
///
/// [`execute`](AgentAdapter::execute) is the whole contract: everything Ducky
/// asks of a provider is one [`RunRequest`], and everything it hears back is an
/// [`AgentOutput`] plus, optionally, live narration on an [`EventSink`].
#[async_trait]
pub trait AgentAdapter: Send + Sync {
    fn id(&self) -> ProviderId;
    async fn status(&self) -> ProviderStatus;
    async fn execute(
        &self,
        request: RunRequest<'_>,
        events: Option<EventSink>,
    ) -> Result<AgentOutput>;

    /// Run a prompt with nobody watching. This is `ducky run`, which wants the
    /// finished output and has no transcript to fill in.
    async fn run(&self, prompt: &str, cwd: &Path, review: bool) -> Result<AgentOutput> {
        self.execute(RunRequest::new(prompt, cwd).review(review), None)
            .await
    }
}

#[derive(Clone)]
pub struct CommandAdapter {
    id: ProviderId,
    config: ProviderConfig,
}
impl CommandAdapter {
    pub fn new(id: ProviderId, config: ProviderConfig) -> Self {
        Self { id, config }
    }
    fn rendered_args(&self, request: &RunRequest<'_>) -> Result<Vec<String>> {
        anyhow::ensure!(
            self.id != ProviderId::Cursor || request.approval != ApprovalMode::AcceptEdits,
            "Cursor accept edits requires Ducky's interactive ACP transport; choose Ask, Plan, or Auto for a headless run"
        );
        let template = if request.review && !self.config.review_args.is_empty() {
            &self.config.review_args
        } else {
            &self.config.args
        };
        let prompt = request.full_prompt();
        let mut args = template
            .iter()
            .map(|arg| arg.replace("{prompt}", &prompt))
            .collect::<Vec<_>>();
        if let Some(session_id) = request.resume {
            args = resume_args(self.id, args, session_id)?;
        }
        approval::apply(self.id, request.approval, &mut args);
        if let Some(model) = request.model {
            match self.id {
                ProviderId::Claude
                | ProviderId::Codex
                | ProviderId::OpenCode
                | ProviderId::Cursor => {
                    args.extend(["--model".into(), model.into()]);
                }
                ProviderId::Mistral => {}
            }
        }
        // The user vouched for this directory, so tell the provider. Codex's
        // guard waiver and Vibe's trust are per invocation. Cursor may persist
        // its own workspace marker; its Workspace preflight discloses that
        // consequence before accepting consent. Ducky writes no provider file.
        if let Some(flag) = request.trusted.then(|| trust_flag(self.id)).flatten()
            && !args.iter().any(|arg| arg == flag)
        {
            args.push(flag.into());
        }
        Ok(args)
    }
}

/// How a provider is told the user trusts this directory.
fn trust_flag(provider: ProviderId) -> Option<&'static str> {
    match provider {
        ProviderId::Codex => Some("--skip-git-repo-check"),
        ProviderId::Mistral | ProviderId::Cursor => Some("--trust"),
        ProviderId::Claude | ProviderId::OpenCode => None,
    }
}

/// Rewrite a provider's non-interactive command so it continues an existing
/// conversation. Every CLI spells this differently, and Codex takes the id as a
/// positional argument of an `exec resume` subcommand rather than as a flag.
fn resume_args(
    provider: ProviderId,
    mut args: Vec<String>,
    session_id: &str,
) -> Result<Vec<String>> {
    match provider {
        ProviderId::Codex => {
            let exec = args
                .iter()
                .position(|arg| arg == "exec")
                .context("resuming codex requires an `exec` command; check its configured args")?;
            args.splice(exec + 1..exec + 1, ["resume".into(), session_id.to_owned()]);
            Ok(args)
        }
        ProviderId::OpenCode => {
            args.extend(["--session".into(), session_id.to_owned()]);
            Ok(args)
        }
        ProviderId::Claude | ProviderId::Mistral | ProviderId::Cursor => {
            args.extend(["--resume".into(), session_id.to_owned()]);
            Ok(args)
        }
    }
}

#[async_trait]
impl AgentAdapter for CommandAdapter {
    fn id(&self) -> ProviderId {
        self.id
    }
    async fn status(&self) -> ProviderStatus {
        let result = Command::new(&self.config.command)
            .arg("--version")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await;
        let (installed, version, last_error) = match result {
            Ok(output) => {
                let text = if output.stdout.is_empty() {
                    &output.stderr
                } else {
                    &output.stdout
                };
                (
                    output.status.success(),
                    Some(String::from_utf8_lossy(text).trim().to_owned()),
                    None,
                )
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (false, None, None),
            Err(error) => (false, None, Some(error.to_string())),
        };
        ProviderStatus {
            id: self.id,
            enabled: self.config.enabled,
            installed,
            version,
            quota: QuotaKnowledge::Unknown,
            cooldown_until: None,
            last_error,
        }
    }
    /// Run the provider, narrating it to `events` as it goes.
    ///
    /// The child's stdout is translated line by line, so the transcript fills in
    /// while the agent is still working. The raw events are still collected and
    /// returned: they remain the record the run is judged by — quota, cost, the
    /// resumable session id — and `/details` shows them verbatim.
    async fn execute(
        &self,
        request: RunRequest<'_>,
        events: Option<EventSink>,
    ) -> Result<AgentOutput> {
        for image in request.images {
            image.bytes()?;
        }
        // A provider that can be asked something is run over the transport that
        // can carry the question — but only when somebody is there to answer.
        // `ducky run` has no mailbox, so it takes the ordinary one-shot path,
        // and so does every provider that cannot be asked at all.
        // Structured images need the rich transport even for a read-only
        // reviewer. A closed mailbox declines any unexpected interaction.
        let interactions = request.interactions.clone().or_else(|| {
            (!request.images.is_empty()).then(|| {
                let (_, receiver) = mpsc::unbounded_channel();
                Arc::new(AsyncMutex::new(receiver))
            })
        });
        if let Some(interactions) = interactions
            && let Some(transport) = interactive::transport_for(self.id)
        {
            return transport
                .run_turn(&self.config.command, request, events, interactions)
                .await;
        }
        anyhow::ensure!(
            request.images.is_empty() || self.id == ProviderId::Codex,
            "{} image attachments require a supported interactive transport; use Claude or Codex in Ducky",
            self.id
        );
        let started_at = SystemTime::now();
        let mut command = Command::new(&self.config.command);
        command
            .args(self.rendered_args(&request)?)
            .current_dir(request.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        match self.id {
            ProviderId::Mistral => {
                if let Some(model) = request.model {
                    command.env("VIBE_ACTIVE_MODEL", model);
                }
            }
            ProviderId::OpenCode => {
                let existing = std::env::var("OPENCODE_CONFIG_CONTENT").ok();
                command.env(
                    "OPENCODE_CONFIG_CONTENT",
                    approval::opencode_config(request.approval, existing.as_deref())?,
                );
            }
            ProviderId::Claude | ProviderId::Codex | ProviderId::Cursor => {}
        }
        for image in request.images {
            command.arg("--image").arg(&image.path);
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("launching {}", self.config.command))?;
        let stdout = child.stdout.take().context("missing agent stdout")?;
        let stderr = child.stderr.take().context("missing agent stderr")?;
        let provider = self.id;
        let sink = events;
        let stdout_sink = sink.clone();
        let stdout_task = tokio::spawn(async move {
            let mut transcoder = transcode::for_provider(provider);
            let mut lines = BufReader::new(stdout).lines();
            let mut events = Vec::new();
            let mut narration = Vec::new();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(sink) = &stdout_sink {
                    narration.clear();
                    transcoder.line(&line, &mut narration);
                    for event in narration.drain(..) {
                        // A closed receiver means the user cancelled or moved
                        // on. The child is still drained so it can exit
                        // cleanly, but nobody is listening any more.
                        let _ = sink.send(event);
                    }
                }
                match serde_json::from_str(&line) {
                    Ok(value) => events.push(AgentEvent::Json(value)),
                    Err(_) => events.push(AgentEvent::Text(line)),
                }
            }
            (events, transcoder)
        });
        let stderr_sink = sink.clone();
        let stderr_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            let mut events = Vec::new();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(sink) = &stderr_sink {
                    let _ = sink.send(RunEvent::Note(line.clone()));
                }
                events.push(AgentEvent::Stderr(line));
            }
            events
        });
        let status = child.wait().await?;
        let (mut events, mut transcoder) = stdout_task.await?;
        events.extend(stderr_task.await?);
        if self.id == ProviderId::Mistral
            && let Some(session_id) = latest_vibe_session_id(request.cwd, started_at)
        {
            events.push(AgentEvent::Json(serde_json::json!({
                "type": "ducky.session",
                "session_id": session_id,
            })));
            if let Some(sink) = &sink {
                let _ = sink.send(RunEvent::Started {
                    session_id: Some(session_id),
                    model: None,
                });
            }
        }
        if let Some(sink) = &sink {
            let mut closing = Vec::new();
            transcoder.finish(status.success(), status.code(), &mut closing);
            for event in closing {
                let _ = sink.send(event);
            }
        }
        Ok(AgentOutput {
            provider: self.id,
            events,
            success: status.success(),
            exit_code: status.code(),
        })
    }
}

fn latest_vibe_session_id(cwd: &Path, started_at: SystemTime) -> Option<String> {
    let vibe_home = std::env::var_os("VIBE_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".vibe")))?;
    find_vibe_session(&vibe_home.join("logs/session"), cwd, started_at)
}

fn find_vibe_session(save_dir: &Path, cwd: &Path, started_at: SystemTime) -> Option<String> {
    let threshold = started_at
        .checked_sub(Duration::from_secs(2))
        .unwrap_or(started_at);
    let mut matches = fs::read_dir(save_dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let meta_path = entry.path().join("meta.json");
            let modified = fs::metadata(&meta_path).ok()?.modified().ok()?;
            if modified < threshold {
                return None;
            }
            let value: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(meta_path).ok()?).ok()?;
            let working_directory = value
                .pointer("/environment/working_directory")
                .and_then(serde_json::Value::as_str)?;
            if Path::new(working_directory) != cwd {
                return None;
            }
            let session_id = value.get("session_id")?.as_str()?.trim();
            (!session_id.is_empty()).then(|| (modified, session_id.to_owned()))
        })
        .collect::<Vec<_>>();
    matches.sort_by_key(|(modified, _)| *modified);
    matches.pop().map(|(_, session_id)| session_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `as_str` is the canonical spelling, so every provider must round-trip
    /// through it. A new variant that forgets an arm fails here rather than
    /// silently dropping out of `/use` completion or the session ledger.
    #[test]
    fn every_provider_round_trips_through_its_canonical_name() {
        for id in ProviderId::ALL {
            assert_eq!(id.as_str().parse::<ProviderId>().unwrap(), id);
            assert_eq!(id.to_string(), id.as_str());
            assert_eq!(
                serde_json::to_value(id).unwrap(),
                serde_json::Value::String(id.as_str().into()),
                "serde must agree with as_str, since the ledger stores both"
            );
        }
    }

    #[test]
    fn mistral_also_answers_to_the_name_of_its_cli() {
        assert_eq!("vibe".parse::<ProviderId>().unwrap(), ProviderId::Mistral);
        assert_eq!(
            " CLAUDE ".parse::<ProviderId>().unwrap(),
            ProviderId::Claude
        );
        assert!("nope".parse::<ProviderId>().is_err());
    }

    fn adapter(id: ProviderId) -> CommandAdapter {
        CommandAdapter::new(
            id,
            ProviderConfig {
                enabled: true,
                command: "agent".into(),
                args: vec!["--json".into(), "{prompt}".into()],
                review_args: vec![],
                strengths: vec![],
                daily_request_limit: None,
            },
        )
    }
    fn args(id: ProviderId, request: RunRequest<'_>) -> Vec<String> {
        adapter(id).rendered_args(&request).unwrap()
    }
    #[test]
    fn adds_model_flag() {
        assert_eq!(
            args(
                ProviderId::Claude,
                RunRequest::new("hi", Path::new(".")).model(Some("opus"))
            ),
            vec!["--json", "hi", "--model", "opus"]
        );
    }
    #[test]
    fn opencode_run_preserves_provider_qualified_model_and_session() {
        let provider = crate::config::Config::default().providers[&ProviderId::OpenCode].clone();
        let adapter = CommandAdapter::new(ProviderId::OpenCode, provider);
        let request = RunRequest::new("hi", Path::new("."))
            .model(Some("openai/gpt-6.1-sol"))
            .resume(Some("ses_exact_123"));
        let args = adapter.rendered_args(&request).unwrap();
        assert_eq!(
            args,
            [
                "run",
                "--standalone",
                "--format",
                "json",
                "hi",
                "--session",
                "ses_exact_123",
                "--agent",
                "build",
                "--model",
                "openai/gpt-6.1-sol"
            ]
        );
        assert_eq!(trust_flag(ProviderId::OpenCode), None);
    }

    #[test]
    fn cursor_headless_pins_native_model_and_session_without_granting_force() {
        let provider = crate::config::Config::default().providers[&ProviderId::Cursor].clone();
        let adapter = CommandAdapter::new(ProviderId::Cursor, provider);
        let request = RunRequest::new("hi", Path::new("."))
            .model(Some("composer-2.5[fast=true]"))
            .resume(Some("cursor-exact-session"));
        assert_eq!(
            adapter.rendered_args(&request).unwrap(),
            [
                "--print",
                "--output-format",
                "stream-json",
                "--stream-partial-output",
                "hi",
                "--resume",
                "cursor-exact-session",
                "--model",
                "composer-2.5[fast=true]"
            ]
        );
        assert!(
            adapter
                .rendered_args(&request.approval(ApprovalMode::AcceptEdits))
                .unwrap_err()
                .to_string()
                .contains("interactive ACP")
        );
        assert_eq!(trust_flag(ProviderId::Cursor), Some("--trust"));
    }

    /// A guard is waived only once the user has answered, and only in the way
    /// that provider spells it. Nothing reaches a provider's command line on its
    /// own.
    #[test]
    fn a_trust_flag_needs_the_users_answer_and_matches_the_provider() {
        for (provider, flag) in [
            (ProviderId::Codex, "--skip-git-repo-check"),
            (ProviderId::Mistral, "--trust"),
            (ProviderId::Cursor, "--trust"),
        ] {
            let untrusted = args(provider, RunRequest::new("hi", Path::new(".")));
            assert!(
                !untrusted.contains(&flag.to_owned()),
                "{provider} waived a guard unasked"
            );

            let trusted = args(
                provider,
                RunRequest::new("hi", Path::new(".")).trusted(true),
            );
            assert!(
                trusted.contains(&flag.to_owned()),
                "{provider} ignored the user's trust"
            );
        }
    }

    /// Claude has no such guard, so nothing is appended to its command.
    #[test]
    fn trust_adds_no_flag_to_a_provider_without_a_guard() {
        let trusted = args(
            ProviderId::Claude,
            RunRequest::new("hi", Path::new(".")).trusted(true),
        );
        assert_eq!(trusted, vec!["--json", "hi"]);
    }

    /// `full_prompt` is the one assembly of preamble and prompt. It used to be
    /// four — one per way of starting a turn — and the three interactive
    /// transports had no test between them: this file's
    /// `an_approval_mode_reaches_both_the_prompt_and_the_command_line` covers
    /// the command line, and nothing covered the other three. Collapsing them
    /// is what makes one test worth writing.
    #[test]
    fn a_plan_mode_turn_is_told_to_plan_before_it_is_told_what_to_do() {
        let planned = RunRequest::new("rename the lexer", Path::new("."))
            .approval(ApprovalMode::Plan)
            .full_prompt();

        assert!(
            planned.starts_with(ApprovalMode::Plan.preamble().unwrap()),
            "the prompt never told the provider to plan: {planned}"
        );
        assert!(
            planned.ends_with("rename the lexer"),
            "the user's prompt was lost behind the preamble: {planned}"
        );
        assert!(
            planned.contains("\n\n"),
            "the preamble ran into the prompt: {planned}"
        );
    }

    /// Every other mode enforces itself on the command line, so a preamble would
    /// be Ducky editing the user's prompt for nothing. The prompt is passed
    /// through byte for byte.
    #[test]
    fn a_mode_that_needs_no_preamble_leaves_the_prompt_alone() {
        for mode in [
            ApprovalMode::Ask,
            ApprovalMode::AcceptEdits,
            ApprovalMode::AutoApprove,
        ] {
            let prompt = RunRequest::new("rename the lexer", Path::new("."))
                .approval(mode)
                .full_prompt();
            assert_eq!(prompt, "rename the lexer", "{mode:?} rewrote the prompt");
        }
    }

    /// The mode has to survive the whole rendering, prompt and flags alike —
    /// including for Vibe, whose only way of hearing about plan mode is the
    /// prompt it is given.
    #[test]
    fn an_approval_mode_reaches_both_the_prompt_and_the_command_line() {
        let planned = args(
            ProviderId::Claude,
            RunRequest::new("hi", Path::new(".")).approval(ApprovalMode::Plan),
        );
        assert!(
            planned[1].starts_with(ApprovalMode::Plan.preamble().unwrap()),
            "the prompt never told the provider to plan: {planned:?}"
        );
        assert!(
            planned[1].ends_with("hi"),
            "the prompt was lost: {planned:?}"
        );
        assert_eq!(&planned[2..], ["--permission-mode", "plan"]);

        // Vibe gets both halves too: the preamble asks it to plan, and `--agent
        // plan` is what holds it to that.
        let vibe = args(
            ProviderId::Mistral,
            RunRequest::new("hi", Path::new(".")).approval(ApprovalMode::Plan),
        );
        assert!(vibe[1].contains("do not act"), "{vibe:?}");
        assert_eq!(&vibe[2..], ["--agent", "plan"], "{vibe:?}");
    }

    #[test]
    fn vibe_uses_environment() {
        assert_eq!(
            args(
                ProviderId::Mistral,
                RunRequest::new("hi", Path::new(".")).model(Some("medium"))
            ),
            // No `--model`: Vibe takes it through `VIBE_ACTIVE_MODEL`. The agent
            // is Vibe's approval policy, and Ducky always names it.
            vec!["--json", "hi", "--agent", "ask"]
        );
    }
    #[test]
    fn resuming_continues_the_provider_conversation_with_the_selected_model() {
        let request = RunRequest::new("hi", Path::new("."))
            .model(Some("opus"))
            .resume(Some("session-123"));
        assert_eq!(
            args(ProviderId::Claude, request.clone()),
            vec!["--json", "hi", "--resume", "session-123", "--model", "opus"]
        );
        assert_eq!(
            args(ProviderId::Mistral, request),
            vec!["--json", "hi", "--resume", "session-123", "--agent", "ask"],
            "vibe passes its model through the environment, not an argument"
        );
    }
    #[test]
    fn codex_resumes_through_its_exec_subcommand_before_the_prompt() {
        let base = vec![
            "exec".to_owned(),
            "--json".to_owned(),
            "--sandbox".to_owned(),
            "workspace-write".to_owned(),
            "implement it".to_owned(),
        ];
        assert_eq!(
            resume_args(ProviderId::Codex, base, "thread-9").unwrap(),
            vec![
                "exec",
                "resume",
                "thread-9",
                "--json",
                "--sandbox",
                "workspace-write",
                "implement it"
            ]
        );
    }
    #[test]
    fn codex_resume_reports_a_configuration_without_exec_instead_of_guessing() {
        let error = resume_args(ProviderId::Codex, vec!["--json".into()], "thread-9")
            .expect_err("codex cannot resume without an exec command");
        assert!(error.to_string().contains("exec"), "{error}");
    }
    #[test]
    fn finds_the_vibe_session_created_for_this_working_directory() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("session_test");
        fs::create_dir_all(&session).unwrap();
        fs::write(
            session.join("meta.json"),
            serde_json::json!({
                "session_id": "vibe-123",
                "environment": {"working_directory": "/work/project"}
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            find_vibe_session(
                temp.path(),
                Path::new("/work/project"),
                SystemTime::now() - Duration::from_secs(1)
            )
            .as_deref(),
            Some("vibe-123")
        );
    }
}
