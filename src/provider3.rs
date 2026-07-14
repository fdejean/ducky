use crate::{config::ProviderConfig, run_event::RunEvent, transcode};
use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    fmt, fs,
    path::{Path, PathBuf},
    process::Stdio,
    str::FromStr,
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::mpsc,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderId {
    Claude,
    Codex,
    Gemini,
    Mistral,
}
impl ProviderId {
    pub const ALL: [Self; 4] = [Self::Claude, Self::Codex, Self::Gemini, Self::Mistral];
}
impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}",
            match self {
                Self::Claude => "claude",
                Self::Codex => "codex",
                Self::Gemini => "gemini",
                Self::Mistral => "mistral",
            }
        )
    }
}
impl FromStr for ProviderId {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "gemini" => Ok(Self::Gemini),
            "mistral" | "vibe" => Ok(Self::Mistral),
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
    pub fn available(&self) -> bool {
        self.enabled
            && self.installed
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

/// One provider invocation. `resume` continues an existing provider-native
/// conversation instead of starting a new one.
#[derive(Debug, Clone, Copy)]
pub struct RunRequest<'a> {
    pub prompt: &'a str,
    pub cwd: &'a Path,
    pub review: bool,
    pub model: Option<&'a str>,
    pub resume: Option<&'a str>,
    /// The user vouched for this directory. Only then will Ducky ask a provider
    /// to waive its own guard for it.
    pub trusted: bool,
}

impl<'a> RunRequest<'a> {
    pub fn new(prompt: &'a str, cwd: &'a Path) -> Self {
        Self {
            prompt,
            cwd,
            review: false,
            model: None,
            resume: None,
            trusted: false,
        }
    }

    /// The user vouched for this directory, so the provider may waive its own
    /// guard for it. See [`crate::preflight`].
    pub fn trusted(mut self, trusted: bool) -> Self {
        self.trusted = trusted;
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
}

/// Where a run's narration goes while it is still running. A run with no sink
/// still completes and still returns its [`AgentOutput`]; it is simply not
/// watched, which is what the non-interactive `ducky run` wants.
pub type EventSink = mpsc::UnboundedSender<RunEvent>;

#[async_trait]
pub trait AgentAdapter: Send + Sync {
    fn id(&self) -> ProviderId;
    async fn status(&self) -> ProviderStatus;
    async fn execute(
        &self,
        request: RunRequest<'_>,
        events: Option<EventSink>,
    ) -> Result<AgentOutput>;
    async fn run(&self, prompt: &str, cwd: &Path, review: bool) -> Result<AgentOutput> {
        self.execute(RunRequest::new(prompt, cwd).review(review), None)
            .await
    }
    async fn run_with_model(
        &self,
        prompt: &str,
        cwd: &Path,
        review: bool,
        model: Option<&str>,
    ) -> Result<AgentOutput> {
        self.execute(
            RunRequest::new(prompt, cwd).review(review).model(model),
            None,
        )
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
    fn rendered_args(&self, request: RunRequest<'_>) -> Result<Vec<String>> {
        let template = if request.review && !self.config.review_args.is_empty() {
            &self.config.review_args
        } else {
            &self.config.args
        };
        let mut args = template
            .iter()
            .map(|arg| arg.replace("{prompt}", request.prompt))
            .collect::<Vec<_>>();
        if let Some(session_id) = request.resume {
            args = resume_args(self.id, args, session_id)?;
        }
        if let Some(model) = request.model
            && self.id != ProviderId::Mistral
        {
            args.extend(["--model".into(), model.into()]);
        }
        // The user vouched for this directory, so tell the provider. Each spells
        // it differently, and neither flag is persisted by the provider: Codex
        // waives its git-repository guard for this run, Vibe trusts the folder
        // for this invocation only. Without the user's answer the run never gets
        // this far. See `crate::preflight`.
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
        ProviderId::Mistral => Some("--trust"),
        ProviderId::Claude | ProviderId::Gemini => None,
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
        ProviderId::Claude | ProviderId::Gemini | ProviderId::Mistral => {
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
        let started_at = SystemTime::now();
        let mut command = Command::new(&self.config.command);
        command
            .args(self.rendered_args(request)?)
            .current_dir(request.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if self.id == ProviderId::Mistral
            && let Some(model) = request.model
        {
            command.env("VIBE_ACTIVE_MODEL", model);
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
        adapter(id).rendered_args(request).unwrap()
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
    /// A guard is waived only once the user has answered, and only in the way
    /// that provider spells it. Nothing reaches a provider's command line on its
    /// own.
    #[test]
    fn a_trust_flag_needs_the_users_answer_and_matches_the_provider() {
        for (provider, flag) in [
            (ProviderId::Codex, "--skip-git-repo-check"),
            (ProviderId::Mistral, "--trust"),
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

    /// Claude and Gemini have no such guard, so nothing is appended to theirs.
    #[test]
    fn trust_adds_no_flag_to_a_provider_without_a_guard() {
        for provider in [ProviderId::Claude, ProviderId::Gemini] {
            let trusted = args(
                provider,
                RunRequest::new("hi", Path::new(".")).trusted(true),
            );
            assert_eq!(trusted, vec!["--json", "hi"]);
        }
    }

    #[test]
    fn vibe_uses_environment() {
        assert_eq!(
            args(
                ProviderId::Mistral,
                RunRequest::new("hi", Path::new(".")).model(Some("medium"))
            ),
            vec!["--json", "hi"]
        );
    }
    #[test]
    fn resuming_continues_the_provider_conversation_with_the_selected_model() {
        let request = RunRequest::new("hi", Path::new("."))
            .model(Some("opus"))
            .resume(Some("session-123"));
        assert_eq!(
            args(ProviderId::Claude, request),
            vec!["--json", "hi", "--resume", "session-123", "--model", "opus"]
        );
        assert_eq!(
            args(ProviderId::Mistral, request),
            vec!["--json", "hi", "--resume", "session-123"],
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
