use crate::{
    Orchestrator, ProviderId,
    agent_tree::{Agent, AgentRun, Node, RunRole, State},
    history::{ChatRole, ChatSummary, HistoryIndex, HistoryScope},
    metadata::{ModelIdentity, extract_model_metadata, extract_session_id},
    models::{ModelCatalog, ModelTier, SelectionMode},
    native_session::{NativeExitStatus, PreparedNativeSession},
    native_usage,
    orchestrator::{ChatProgress, ChatResult, NativeSessionSpec, ResumeTarget},
    preflight::{self, TrustRequest, is_version_controlled},
    quota::{ProviderMetadata, QuotaWindow, extract as extract_quota},
    resume::{PickerAction, ResumePicker},
    routing_policy::{ProviderPolicy, RoutingStrategy, UnknownQuota},
    run_event::{RunEvent, ToolOutcome},
    trust::Trust,
    usage::{self, UsageSummary},
};
use anyhow::Result;
use chrono::{DateTime, Utc};
use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate},
};
use ratatui::{
    DefaultTerminal, Frame,
    layout::{Constraint, Layout, Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Padding, Paragraph, Wrap},
};
use std::{
    cell::Cell,
    collections::BTreeMap,
    path::PathBuf,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{process::Command, sync::mpsc, task::JoinHandle, time::MissedTickBehavior};

/// Chats listed per provider. A long-lived provider store holds thousands of
/// conversations; the picker only needs the recent ones to stay useful.
const HISTORY_LIMIT_PER_PROVIDER: usize = 50;

const COMMANDS: &[(&str, &str)] = &[
    ("/status", "Open the session and provider panel"),
    ("/usage", "Open the panel on observed usage"),
    ("/config", "Open the panel on configuration"),
    ("/use", "Choose auto or one provider"),
    ("/model", "Choose auto or a concrete model"),
    ("/tier", "Choose Frontier, Balanced, or Fast"),
    (
        "/routing",
        "Set the quota policy for automatic provider choice",
    ),
    ("/agents", "Enable, disable, or inspect sub-agents"),
    (
        "/trust",
        "Allow providers to edit this directory without git",
    ),
    ("/resume", "Restore a past chat from any provider"),
    ("/session", "Resume this chat in its provider CLI"),
    ("/details", "Toggle raw provider events"),
    ("/new", "Start a new conversation"),
    ("/help", "Show commands and keys"),
    ("/quit", "Exit Ducky"),
];

/// One block of the transcript.
///
/// An agent run is kept as the tree the provider narrated, not as text, so the
/// renderer can nest a sub-agent under the tool call that spawned it and keep
/// updating it while it runs. Ducky's reviewer is a `Run` like any other.
enum Entry {
    User(String),
    Status(String),
    /// Boxed: a run carries a whole agent tree, and most entries are a line of
    /// text.
    Run(Box<AgentRun>),
}
#[derive(Clone)]
struct Suggestion {
    value: String,
    description: String,
}
#[derive(Clone)]
struct ProviderSessionEntry {
    provider: ProviderId,
    native_id: Option<String>,
    title: String,
    status: String,
    effort: String,
    model: ModelIdentity,
}
/// Pages of the interactive panel that `/status` and its siblings open over the
/// transcript.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    Status,
    Providers,
    Usage,
    Agents,
    Config,
}

impl Tab {
    const ALL: [Tab; 5] = [
        Tab::Status,
        Tab::Providers,
        Tab::Usage,
        Tab::Agents,
        Tab::Config,
    ];

    fn title(self) -> &'static str {
        match self {
            Tab::Status => "Status",
            Tab::Providers => "Providers",
            Tab::Usage => "Usage",
            Tab::Agents => "Agents",
            Tab::Config => "Config",
        }
    }

    /// Sub-tabs shown on a second row. Empty for single-page tabs.
    fn sections(self) -> &'static [&'static str] {
        match self {
            Tab::Config => &["Routing", "Policy", "Providers"],
            _ => &[],
        }
    }

    fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|tab| *tab == self)
            .unwrap_or_default()
    }

    fn step(self, delta: isize) -> Self {
        let count = Self::ALL.len() as isize;
        let next = (self.index() as isize + delta).rem_euclid(count);
        Self::ALL[next as usize]
    }
}

/// The panel keeps its own scroll position. `draw` measures the rendered content
/// and owns the upper bound, so key handling never has to guess the height.
struct Panel {
    tab: Tab,
    section: usize,
    scroll: Cell<u16>,
    maximum_scroll: Cell<u16>,
}

impl Panel {
    fn new(tab: Tab) -> Self {
        Self {
            tab,
            section: 0,
            scroll: Cell::new(0),
            maximum_scroll: Cell::new(0),
        }
    }

    /// Landing on a tab starts it at the top, on its first section.
    fn select(&mut self, tab: Tab) {
        if self.tab != tab {
            self.tab = tab;
            self.section = 0;
            self.scroll.set(0);
        }
    }

    fn cycle_tab(&mut self, delta: isize) {
        self.select(self.tab.step(delta));
    }

    fn cycle_section(&mut self, delta: isize) {
        let count = self.tab.sections().len();
        if count == 0 {
            return;
        }
        let next = (self.section as isize + delta).rem_euclid(count as isize);
        self.section = next as usize;
        self.scroll.set(0);
    }

    fn scroll_by(&self, lines: i32) {
        let maximum = i32::from(self.maximum_scroll.get());
        let next = (i32::from(self.scroll.get()) + lines).clamp(0, maximum);
        self.scroll.set(next as u16);
    }

    fn scroll_to_end(&self) {
        self.scroll.set(self.maximum_scroll.get());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ComposerFocus {
    Input,
    Sessions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RunPhase {
    Routing,
    Working {
        role: RunRole,
        provider: ProviderId,
        model: String,
        reviewer: Option<ProviderId>,
    },
}

/// The turn currently in flight: what Ducky is doing, and which agent in the
/// transcript each provider's narration belongs to.
struct ActiveRun {
    phase: RunPhase,
    started_at: Instant,
    phase_started_at: Instant,
    /// Where in the transcript the primary's and the reviewer's runs live, so
    /// their events can be folded in as they arrive.
    primary: Option<usize>,
    reviewer: Option<usize>,
}

impl ActiveRun {
    fn new() -> Self {
        Self {
            phase: RunPhase::Routing,
            started_at: Instant::now(),
            phase_started_at: Instant::now(),
            primary: None,
            reviewer: None,
        }
    }

    fn entry(&self, role: RunRole) -> Option<usize> {
        match role {
            RunRole::Primary => self.primary,
            RunRole::Reviewer => self.reviewer,
        }
    }

    fn track(&mut self, role: RunRole, entry: usize) {
        match role {
            RunRole::Primary => self.primary = Some(entry),
            RunRole::Reviewer => self.reviewer = Some(entry),
        }
    }

    fn phase(&mut self, next: RunPhase) {
        if next != self.phase {
            self.phase = next;
            self.phase_started_at = Instant::now();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollState {
    Follow,
    Manual { lines_from_bottom: u16 },
}

impl ScrollState {
    fn up(self, lines: u16) -> Self {
        match self {
            Self::Follow => Self::Manual {
                lines_from_bottom: lines,
            },
            Self::Manual { lines_from_bottom } => Self::Manual {
                lines_from_bottom: lines_from_bottom.saturating_add(lines),
            },
        }
    }

    fn down(self, lines: u16) -> Self {
        match self {
            Self::Follow => Self::Follow,
            Self::Manual { lines_from_bottom } if lines_from_bottom <= lines => Self::Follow,
            Self::Manual { lines_from_bottom } => Self::Manual {
                lines_from_bottom: lines_from_bottom - lines,
            },
        }
    }

    fn offset(self, maximum: u16) -> u16 {
        match self {
            Self::Follow => maximum,
            Self::Manual { lines_from_bottom } => maximum.saturating_sub(lines_from_bottom),
        }
    }
}

/// The "do you trust this directory?" question, waiting on an answer.
///
/// It holds the prompt that raised it, so answering resends that prompt rather
/// than making the user retype it. Nothing was spent to get here.
struct TrustDialog {
    request: TrustRequest,
    /// The "don't ask again" checkbox. Off by default: remembering an answer to
    /// a safety question is the deliberate choice, not the accident.
    remember: bool,
    /// Which button is focused. Starts on "No", so a stray Enter cannot trust a
    /// directory by accident.
    trust: bool,
    pending: Option<PendingPrompt>,
}

/// The prompt a trust question interrupted, ready to be resent once answered.
struct PendingPrompt {
    prompt: String,
    title: String,
    effort: String,
}

struct App<'a> {
    orchestrator: &'a Orchestrator,
    catalog: ModelCatalog,
    cwd: PathBuf,
    trust_dialog: Option<TrustDialog>,
    entries: Vec<Entry>,
    input: String,
    cursor: usize,
    selection: SelectionMode,
    active_provider: Option<ProviderId>,
    active_model: Option<ModelIdentity>,
    reviewer_model: Option<ModelIdentity>,
    details: bool,
    subagents: bool,
    activity: String,
    status: String,
    scroll: ScrollState,
    quit: bool,
    completion: usize,
    panel: Option<Panel>,
    provider_statuses: BTreeMap<ProviderId, crate::ProviderStatus>,
    quota: BTreeMap<ProviderId, ProviderMetadata>,
    observed_usage: BTreeMap<ProviderId, UsageSummary>,
    status_refreshed_at: Option<Instant>,
    status_refresh: Option<
        JoinHandle<(
            BTreeMap<ProviderId, crate::ProviderStatus>,
            BTreeMap<ProviderId, ProviderMetadata>,
        )>,
    >,
    gemini_resume_probe: Option<JoinHandle<Option<bool>>>,
    gemini_resume_supported: Option<bool>,
    resume_picker: Option<ResumePicker>,
    history_scan: Option<JoinHandle<Vec<ChatSummary>>>,
    /// The provider conversation the next prompt continues, set by restoring a
    /// chat. While it is set, the provider supplies the context itself instead
    /// of Ducky replaying the transcript as text.
    resume_target: Option<ResumeTarget>,
    active_run: Option<ActiveRun>,
    composer_focus: ComposerFocus,
    session_selection: usize,
    provider_sessions: Vec<ProviderSessionEntry>,
    prepared_session: Option<PreparedNativeSession>,
    session_input_tokens: u64,
    session_output_tokens: u64,
}

impl<'a> App<'a> {
    fn new(orchestrator: &'a Orchestrator, cwd: PathBuf) -> Self {
        Self {
            orchestrator,
            catalog: orchestrator.catalog().clone(),
            cwd,
            entries: vec![Entry::Status("Ready. Type / to browse commands.".into())],
            input: String::new(),
            cursor: 0,
            selection: SelectionMode::default(),
            active_provider: None,
            active_model: None,
            reviewer_model: None,
            details: false,
            subagents: true,
            activity: "Primary: idle  ·  Sub-agents: enabled".into(),
            status: "ready".into(),
            scroll: ScrollState::Follow,
            quit: false,
            completion: 0,
            panel: None,
            provider_statuses: BTreeMap::new(),
            quota: BTreeMap::new(),
            observed_usage: BTreeMap::new(),
            status_refreshed_at: None,
            status_refresh: None,
            gemini_resume_probe: None,
            gemini_resume_supported: None,
            resume_picker: None,
            trust_dialog: None,
            history_scan: None,
            resume_target: None,
            active_run: None,
            composer_focus: ComposerFocus::Input,
            session_selection: 0,
            provider_sessions: Vec::new(),
            prepared_session: None,
            session_input_tokens: 0,
            session_output_tokens: 0,
        }
    }
    async fn run(mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        self.refresh_status();
        terminal.draw(|frame| self.draw(frame))?;
        while !self.quit {
            let mut redraw = self.finish_status_refresh().await;
            redraw |= self.finish_gemini_resume_probe().await;
            redraw |= self.finish_history_scan().await;
            // Drain every pending event. A resize must repaint on its own, so it
            // cannot wait for the next keypress to reach `draw`.
            while event::poll(Duration::from_millis(16))? {
                match event::read()? {
                    Event::Key(key) => {
                        self.key(key, terminal).await?;
                        redraw = true;
                    }
                    Event::Resize(columns, rows) => {
                        self.resize((columns, rows));
                        redraw = true;
                    }
                    _ => {}
                }
                if self.quit {
                    break;
                }
            }
            if redraw {
                terminal.draw(|frame| self.draw(frame))?;
            }
        }
        Ok(())
    }

    /// Ratatui re-measures the transcript and panel on the next `draw`, and both
    /// scroll offsets saturate against the new content height. The prewarmed
    /// provider PTY has to be told separately so its first attached frame is
    /// already laid out for the new size.
    fn resize(&mut self, size: (u16, u16)) {
        if let Some(prepared) = self.prepared_session.as_ref() {
            prepared.resize(size);
        }
    }

    async fn key(&mut self, key: KeyEvent, terminal: &mut DefaultTerminal) -> Result<()> {
        if key.kind != KeyEventKind::Press {
            return Ok(());
        }
        if key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL {
            self.quit = true;
            return Ok(());
        }
        // The trust question is modal, and outranks even the picker: it is a
        // safety decision, and nothing else may run until it is answered.
        if self.trust_dialog.is_some() {
            self.trust_key(key, terminal).await?;
            return Ok(());
        }
        // The picker is modal: it owns every key, including the characters that
        // would otherwise edit the composer.
        if self.resume_picker.is_some() {
            self.resume_key(key).await;
            return Ok(());
        }
        if self.panel.is_some() {
            self.panel_key(key);
            return Ok(());
        }
        if key.code == KeyCode::Char('o') && key.modifiers == KeyModifiers::CONTROL {
            self.open_latest_session(None, terminal).await;
            return Ok(());
        }
        if self.composer_focus == ComposerFocus::Sessions {
            match key.code {
                KeyCode::Esc | KeyCode::Up => self.composer_focus = ComposerFocus::Input,
                KeyCode::Left => {
                    self.session_selection = self.session_selection.saturating_sub(1);
                }
                KeyCode::Right | KeyCode::Down => {
                    self.session_selection = (self.session_selection + 1)
                        .min(self.provider_sessions.len().saturating_sub(1));
                }
                KeyCode::Enter => {
                    self.open_session_at(self.session_selection, terminal).await;
                }
                _ => {}
            }
            return Ok(());
        }
        let suggestions = self.suggestions();
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => {
                self.input.clear();
                self.cursor = 0;
                self.completion = 0;
            }
            (KeyCode::Tab, _) => self.apply_completion(&suggestions),
            (KeyCode::Enter, _) => {
                if !suggestions.is_empty() && !self.is_complete_command() {
                    self.apply_completion(&suggestions)
                } else {
                    self.submit(terminal).await?
                }
            }
            (KeyCode::Up, _) if !suggestions.is_empty() => {
                self.completion = self.completion.saturating_sub(1)
            }
            (KeyCode::Down, _) if !suggestions.is_empty() => {
                self.completion = (self.completion + 1).min(suggestions.len() - 1)
            }
            (KeyCode::Up, _) => self.scroll = self.scroll.up(2),
            (KeyCode::Down, _) if self.input.is_empty() && !self.provider_sessions.is_empty() => {
                self.composer_focus = ComposerFocus::Sessions;
                self.session_selection = self.provider_sessions.len() - 1;
            }
            (KeyCode::Down, _) => self.scroll = self.scroll.down(2),
            (KeyCode::PageUp, _) => self.scroll = self.scroll.up(12),
            (KeyCode::PageDown, _) => self.scroll = self.scroll.down(12),
            (KeyCode::Left, _) => self.cursor = self.cursor.saturating_sub(1),
            (KeyCode::Right, _) => self.cursor = (self.cursor + 1).min(self.input.chars().count()),
            (KeyCode::Home, _) => self.cursor = 0,
            (KeyCode::End, _) => self.cursor = self.input.chars().count(),
            (KeyCode::Backspace, _) => self.backspace(),
            (KeyCode::Delete, _) => self.delete(),
            (KeyCode::Char(ch), _) => self.insert(ch),
            _ => {}
        }
        Ok(())
    }

    async fn submit(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        let input = self.input.trim().to_owned();
        self.input.clear();
        self.cursor = 0;
        self.completion = 0;
        self.composer_focus = ComposerFocus::Input;
        if input.is_empty() {
            return Ok(());
        }
        if input.starts_with('/') {
            self.command(&input, terminal).await;
            return Ok(());
        }
        if let Some(conflict) = self.resume_conflict() {
            self.status_card("Locked provider conflicts with this chat", conflict);
            return Ok(());
        }
        // A new Ducky task supersedes the idle native-session preview. This
        // keeps background work bounded to a single useful process.
        self.prepared_session = None;
        self.entries.push(Entry::User(input.clone()));
        // A resumed conversation lives in the provider, which replays its own
        // context. Wrapping the transcript in again would duplicate it.
        let prompt = if self.resume_target.is_some() {
            input.clone()
        } else {
            self.context_prompt(&input)
        };
        let effort = self.effort_label();
        self.send(
            PendingPrompt {
                prompt,
                title: input,
                effort,
            },
            terminal,
        )
        .await
    }

    /// Runs one turn, and puts a trust question to the user instead if a
    /// provider needs this directory vouched for first.
    ///
    /// The prompt rides along on the question, so answering it sends the turn
    /// the user already asked for rather than making them retype it.
    async fn send(&mut self, pending: PendingPrompt, terminal: &mut DefaultTerminal) -> Result<()> {
        self.status = "routing request".into();
        self.activity =
            "Primary: selecting provider/model  ·  Sub-agent: pending task classification".into();
        match self.wait_for_chat(pending.prompt.clone(), terminal).await? {
            Some(Ok(result)) => {
                self.finish_chat(result, pending.title, pending.effort);
            }
            Some(Err(error)) => match error.downcast_ref::<TrustRequest>() {
                // Not a failure: nothing was spent. Either the user has a
                // question to answer, or they already answered it and this
                // provider cannot work here — which is an outcome, not a crash.
                Some(request) => {
                    if self.orchestrator.directory_trust(&self.cwd) == Some(Trust::Untrusted) {
                        self.status_card("Directory not trusted", request.declined());
                        self.activity = "Primary: idle".into();
                        self.status = "nothing was sent".into();
                    } else {
                        self.open_trust_dialog(request.clone(), Some(pending));
                    }
                }
                None => {
                    self.status_card("Request failed", format!("{error:#}"));
                    self.activity = "Primary: failed  ·  Sub-agents: not started".into();
                    self.status = "failed".into();
                }
            },
            None => {
                self.status_card("Request cancelled", "The provider process was stopped.");
                self.activity = "Primary: cancelled  ·  Sub-agents: not started".into();
                self.status = "cancelled".into();
            }
        }
        self.scroll = ScrollState::Follow;
        Ok(())
    }

    /// The trust question this directory raises, if any provider raises one.
    ///
    /// Codex speaks first because it refuses outright, where Vibe only loses
    /// AGENTS.md — the harder consequence is the one worth stating.
    fn trust_question(&self) -> Option<TrustRequest> {
        ProviderId::ALL
            .into_iter()
            .find_map(|provider| preflight::request(provider, &self.cwd))
    }

    fn open_trust_dialog(&mut self, request: TrustRequest, pending: Option<PendingPrompt>) {
        self.panel = None;
        self.resume_picker = None;
        self.activity = format!("Primary: {} · waiting on you", request.provider);
        self.status = "nothing was sent".into();
        self.trust_dialog = Some(TrustDialog {
            request,
            remember: false,
            trust: false,
            pending,
        });
    }

    /// The trust dialog owns every key while it is open.
    ///
    /// Enter answers with the focused button, which starts on "No": a safety
    /// question must not be answerable by a reflex Enter.
    async fn trust_key(&mut self, key: KeyEvent, terminal: &mut DefaultTerminal) -> Result<()> {
        let Some(dialog) = self.trust_dialog.as_mut() else {
            return Ok(());
        };
        match key.code {
            KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                dialog.trust = !dialog.trust;
            }
            KeyCode::Char(' ') => dialog.remember = !dialog.remember,
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                dialog.trust = true;
                self.answer_trust(terminal).await?;
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                dialog.trust = false;
                self.answer_trust(terminal).await?;
            }
            KeyCode::Enter => self.answer_trust(terminal).await?,
            _ => {}
        }
        Ok(())
    }

    /// Records the answer, then resends the prompt the question interrupted.
    async fn answer_trust(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        let Some(dialog) = self.trust_dialog.take() else {
            return Ok(());
        };
        let trust = if dialog.trust {
            Trust::Trusted
        } else {
            Trust::Untrusted
        };
        if let Err(error) =
            self.orchestrator
                .answer_directory_trust(&self.cwd, trust, dialog.remember)
        {
            self.status_card("Could not save your answer", format!("{error:#}"));
        }
        if !dialog.trust {
            self.status_card("Directory not trusted", dialog.request.declined());
            self.activity = "Primary: idle".into();
            self.status = "nothing was sent".into();
            return Ok(());
        }
        self.status = if dialog.remember {
            "directory trusted · remembered".into()
        } else {
            "directory trusted for this session".into()
        };
        // The user said yes to the question the prompt raised, so send it.
        match dialog.pending {
            Some(pending) => self.send(pending, terminal).await,
            None => Ok(()),
        }
    }

    /// Close out a finished turn.
    ///
    /// The transcript already holds everything the agents said — it was folded
    /// in as it streamed — so nothing is appended here. What is left is the
    /// bookkeeping that only the completed run can settle: the model the
    /// provider actually used, its quota, its tokens, and the session id needed
    /// to resume it.
    fn finish_chat(&mut self, result: ChatResult, title: String, effort: String) {
        let requested = &result.primary_model.id;
        let metadata = extract_model_metadata(&result.primary, Some(requested));
        let actual = metadata.primary.clone().unwrap_or(ModelIdentity {
            id: requested.clone(),
            display_name: result.primary_model.display_name.clone(),
        });
        self.active_provider = Some(result.decision.lead);
        self.active_model = Some(actual.clone());
        self.quota
            .insert(result.decision.lead, extract_quota(&result.primary));
        self.orchestrator.update_quota(&self.quota);
        if let Ok(sample) = usage::capture(&result.primary) {
            self.session_input_tokens = self
                .session_input_tokens
                .saturating_add(sample.input_tokens)
                .saturating_add(sample.cache_tokens);
            self.session_output_tokens = self
                .session_output_tokens
                .saturating_add(sample.output_tokens);
        }
        self.reload_usage();
        // A continued turn stays inside the conversation it continues, so its
        // strip entry is updated rather than duplicated. Providers keep the same
        // identifier across a resume, but the reported one still wins if it
        // changed.
        let continued = self
            .resume_target
            .as_ref()
            .filter(|target| target.provider == result.decision.lead)
            .cloned();
        let native_id = extract_session_id(&result.primary)
            .or_else(|| continued.as_ref().map(|target| target.session_id.clone()));
        let session_status = if native_id.is_some() {
            "complete"
        } else {
            "resume unavailable"
        };
        let entry = ProviderSessionEntry {
            provider: result.decision.lead,
            native_id: native_id.clone(),
            title: compact_title(&title, 28),
            status: session_status.into(),
            effort,
            model: actual.clone(),
        };
        let existing = continued.as_ref().and_then(|target| {
            self.provider_sessions.iter().position(|session| {
                session.provider == target.provider
                    && session.native_id.as_deref() == Some(target.session_id.as_str())
            })
        });
        match existing {
            Some(index) => {
                self.provider_sessions[index] = entry;
                self.session_selection = index;
            }
            None => {
                self.provider_sessions.push(entry);
                self.session_selection = self.provider_sessions.len() - 1;
            }
        }
        self.resume_target = continued.and(native_id.map(|session_id| ResumeTarget {
            provider: result.decision.lead,
            session_id,
        }));
        // The provider names the model it really used only once it is running,
        // and a sub-agent may have been given a different one. Correct the run
        // now that the whole stream has been seen.
        self.retitle_run(RunRole::Primary, &actual);

        if let Some(review) = result.reviewer {
            let provider = review.provider;
            let requested = result.reviewer_model.as_ref().map(|m| m.id.as_str());
            let meta = extract_model_metadata(&review, requested);
            let model = meta.primary.or_else(|| {
                result.reviewer_model.map(|m| ModelIdentity {
                    id: m.id,
                    display_name: m.display_name,
                })
            });
            if let Ok(sample) = usage::capture(&review) {
                self.session_input_tokens = self
                    .session_input_tokens
                    .saturating_add(sample.input_tokens)
                    .saturating_add(sample.cache_tokens);
                self.session_output_tokens = self
                    .session_output_tokens
                    .saturating_add(sample.output_tokens);
            }
            self.reload_usage();
            self.quota.insert(provider, extract_quota(&review));
            self.orchestrator.update_quota(&self.quota);
            self.reviewer_model = model.clone();
            if let Some(model) = &model {
                self.retitle_run(RunRole::Reviewer, model);
            }
            self.activity = format!(
                "Primary: {} / {} · done  │  Reviewer: {} / {} · done",
                result.decision.lead,
                actual.display_name,
                provider,
                model
                    .map(|m| m.display_name)
                    .unwrap_or_else(|| "default model".into())
            );
        } else {
            self.reviewer_model = None;
            self.activity = format!(
                "Primary: {} / {} · done  │  Reviewer: skipped by policy",
                result.decision.lead, actual.display_name
            );
        }
        self.status = "request complete".into();
        self.prewarm_session(self.session_selection);
    }

    /// Record the model a finished run actually used, when the provider only
    /// revealed it in its final report.
    fn retitle_run(&mut self, role: RunRole, model: &ModelIdentity) {
        let entry = self.active_run.as_ref().and_then(|run| run.entry(role));
        // `active_run` is cleared before this point on the normal path, so fall
        // back to the last run of that role in the transcript.
        let entry = entry.or_else(|| {
            self.entries
                .iter()
                .rposition(|entry| matches!(entry, Entry::Run(run) if run.role == role))
        });
        if let Some(Entry::Run(run)) = entry.and_then(|entry| self.entries.get_mut(entry))
            && run.root.model.is_none()
        {
            run.root.model = Some(model.clone());
        }
    }

    async fn command(&mut self, input: &str, terminal: &mut DefaultTerminal) {
        let mut parts = input.split_whitespace();
        let command = parts.next().unwrap_or("");
        match command {
            "/quit" | "/exit" | "/q" => self.quit = true,
            "/new" | "/clear" => {
                self.entries.clear();
                self.active_provider = None;
                self.active_model = None;
                self.reviewer_model = None;
                // A fresh conversation is nobody's continuation.
                self.resume_target = None;
                self.activity = "Primary: idle  ·  Sub-agents: enabled".into();
                self.status = "new conversation".into();
                self.session_input_tokens = 0;
                self.session_output_tokens = 0;
                self.provider_sessions.clear();
                self.prepared_session = None;
                self.session_selection = 0;
            }
            "/status" => {
                self.open_panel(Tab::Status);
                self.refresh_status();
            }
            "/config" => self.open_panel(Tab::Config),
            "/usage" => match parts.next() {
                // A named provider stays a transcript card; the bare command
                // opens the panel where the same numbers live beside the bars.
                Some(value) => {
                    let provider = value.parse().ok();
                    self.status_card(
                        "Observed usage",
                        usage::format(provider).unwrap_or_else(|e| format!("Unavailable: {e}")),
                    );
                }
                None => {
                    self.reload_usage();
                    self.open_panel(Tab::Usage);
                }
            },
            "/tier" => match parts.next().and_then(|v| v.parse::<ModelTier>().ok()) {
                Some(tier) => {
                    self.selection = match self.selection.clone() {
                        SelectionMode::Auto { .. } => SelectionMode::Auto { tier },
                        SelectionMode::Provider { provider, .. } => {
                            SelectionMode::Provider { provider, tier }
                        }
                        SelectionMode::Model { provider, .. } => {
                            SelectionMode::Provider { provider, tier }
                        }
                    };
                    self.status = format!("tier set to {tier}");
                }
                None => self.status_card(
                    "Tier",
                    format!(
                        "Current: {}\nChoose Frontier, Balanced, or Fast.",
                        self.selection
                            .tier()
                            .map(|t| t.to_string())
                            .unwrap_or_else(|| "direct model".into())
                    ),
                ),
            },
            "/use" => match parts.next() {
                Some("auto") | None => {
                    let tier = self.selection.tier().unwrap_or_default();
                    self.selection = SelectionMode::Auto { tier };
                    self.status = "automatic provider routing".into();
                }
                Some(value) => match value.parse() {
                    Ok(provider) => {
                        let tier = self.selection.tier().unwrap_or_default();
                        self.selection = SelectionMode::Provider { provider, tier };
                        self.status = format!("provider locked to {provider}");
                    }
                    Err(_) => self.status_card(
                        "Provider",
                        "Choose auto, claude, codex, gemini, or mistral.",
                    ),
                },
            },
            "/auto" => {
                let tier = self.selection.tier().unwrap_or_default();
                self.selection = SelectionMode::Auto { tier };
                self.status = "automatic routing".into();
            }
            "/model" => match parts.next() {
                None => self.status_card(
                    "Model",
                    format!(
                        "Current: {}\nUse /model auto or /model provider/model-id.",
                        self.selection_label()
                    ),
                ),
                Some("auto") => {
                    let tier = self.selection.tier().unwrap_or_default();
                    self.selection = SelectionMode::Auto { tier };
                    self.status = "automatic model selection".into();
                }
                Some(value) => match self.parse_model(value) {
                    Some((provider, id)) => {
                        self.selection = SelectionMode::Model {
                            provider,
                            model_id: id.clone(),
                        };
                        self.status = format!("model locked to {provider}/{id}");
                    }
                    None => self
                        .status_card("Model", "Unknown model. Type /model and use Tab to browse."),
                },
            },
            // Ask the same question the providers raise, so an answer can be
            // given or revised on purpose rather than only when something is
            // blocked.
            "/trust" => match self.trust_question() {
                Some(request) => self.open_trust_dialog(request, None),
                None => self.status_card(
                    "Nothing to trust here",
                    format!(
                        "git tracks this directory and every provider already runs here normally, so an agent's edits stay recoverable.\n\n  {}",
                        self.cwd.display()
                    ),
                ),
            },
            "/agents" => match parts.next() {
                Some("on") | Some("auto") => {
                    self.subagents = true;
                    self.status = "adaptive sub-agents enabled".into();
                }
                Some("off") => {
                    self.subagents = false;
                    self.status = "sub-agents disabled".into();
                }
                _ => self.open_panel(Tab::Agents),
            },
            "/session" | "/enter" => {
                let requested = match parts.next() {
                    Some(value) => match value.parse() {
                        Ok(provider) => Some(provider),
                        Err(_) => {
                            self.status_card(
                                "Native session",
                                "Choose claude, codex, gemini, or mistral.",
                            );
                            return;
                        }
                    },
                    None => None,
                };
                self.open_latest_session(requested, terminal).await;
            }
            "/resume" => match parts.next().map(str::parse::<ProviderId>) {
                Some(Ok(provider)) => self.open_resume_picker(Some(provider)),
                Some(Err(_)) => self.status_card(
                    "Restore a chat",
                    "Choose claude, codex, gemini, or mistral, or run /resume for every provider.",
                ),
                None => self.open_resume_picker(None),
            },
            "/routing" => self.routing_command(parts.collect::<Vec<_>>().as_slice()),
            "/details" => {
                self.details = !self.details;
                self.status = format!(
                    "protocol details {}",
                    if self.details { "shown" } else { "hidden" }
                );
            }
            "/help" => self.status_card(
                "Commands",
                COMMANDS
                    .iter()
                    .map(|(n, d)| format!("{n:<12} {d}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => self.status_card(
                "Unknown command",
                format!("{command}\nType / to browse available commands."),
            ),
        }
    }

    /// A restored chat belongs to its own provider, so a lock on a different one
    /// is a genuine conflict between two explicit choices rather than something
    /// to resolve silently.
    fn resume_conflict(&self) -> Option<String> {
        let target = self.resume_target.as_ref()?;
        let locked = self.selection.provider()?;
        (locked != target.provider).then(|| {
            format!(
                "This conversation belongs to {}, but {} is locked.\nRun /use auto to continue it, or /new to start a fresh chat with {}.",
                provider_title(target.provider),
                provider_title(locked),
                provider_title(locked)
            )
        })
    }

    async fn wait_for_chat(
        &mut self,
        prompt: String,
        terminal: &mut DefaultTerminal,
    ) -> Result<Option<Result<ChatResult>>> {
        let selection = self.selection.clone();
        let cwd = self.cwd.clone();
        let subagents = self.subagents;
        let resume = self.resume_target.clone();
        let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
        let request = self.orchestrator.chat_selected_with_progress(
            &prompt,
            &selection,
            &cwd,
            subagents,
            Some(progress_tx),
            resume.as_ref(),
        );
        tokio::pin!(request);
        self.active_run = Some(ActiveRun::new());
        let mut ticker = tokio::time::interval(Duration::from_millis(100));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                result = &mut request => {
                    // The turn is over, but its last events may still be in
                    // flight behind it — including the one that marks each run
                    // finished. Dropping those would leave the transcript
                    // spinning forever on an agent that already answered.
                    // Every sender is gone once the request returns, so this
                    // drains and ends rather than blocking.
                    while let Some(progress) = progress_rx.recv().await {
                        self.progress(progress);
                    }
                    self.active_run = None;
                    return Ok(Some(result));
                }
                Some(progress) = progress_rx.recv() => {
                    // A busy agent narrates far faster than a terminal can
                    // usefully repaint, so the queue is drained and drawn once
                    // rather than redrawn per token.
                    self.progress(progress);
                    while let Ok(progress) = progress_rx.try_recv() {
                        self.progress(progress);
                    }
                    terminal.draw(|frame| self.draw(frame))?;
                }
                _ = ticker.tick() => {
                    if self.running_cancel_requested()? {
                        self.cancel_active_runs();
                        self.active_run = None;
                        return Ok(None);
                    }
                    // Redrawn even with nothing new, so spinners and the
                    // elapsed clocks on running agents keep moving.
                    terminal.draw(|frame| self.draw(frame))?;
                }
            }
        }
    }

    /// Fold one thing that happened into the transcript.
    fn progress(&mut self, progress: ChatProgress) {
        match progress {
            ChatProgress::Routing => {
                if let Some(active) = self.active_run.as_mut() {
                    active.phase(RunPhase::Routing);
                }
                self.activity = "Primary: selecting provider/model  ·  Sub-agents: pending".into();
            }
            ChatProgress::RunStarting {
                role,
                provider,
                model,
                reviewer,
            } => {
                self.entries.push(Entry::Run(Box::new(AgentRun::new(
                    role,
                    provider,
                    Some(model.clone()),
                ))));
                let entry = self.entries.len() - 1;
                if let Some(active) = self.active_run.as_mut() {
                    active.track(role, entry);
                    active.phase(RunPhase::Working {
                        role,
                        provider,
                        model: model.display_name.clone(),
                        reviewer,
                    });
                }
                if role == RunRole::Primary {
                    self.active_provider = Some(provider);
                    self.active_model = Some(model);
                } else {
                    self.reviewer_model = Some(model);
                }
            }
            ChatProgress::Event { role, event } => {
                let Some(entry) = self.active_run.as_ref().and_then(|run| run.entry(role)) else {
                    return;
                };
                if let Some(Entry::Run(run)) = self.entries.get_mut(entry) {
                    run.apply(event);
                }
            }
            ChatProgress::RunFinished { .. } => {}
            ChatProgress::ReviewerSkipped => {
                self.reviewer_model = None;
            }
        }
    }

    /// Esc during a turn abandons it. The provider is killed on drop, so the
    /// agents it left running must be stopped here or they spin forever.
    fn cancel_active_runs(&mut self) {
        let entries = self
            .active_run
            .as_ref()
            .map(|run| [run.primary, run.reviewer])
            .unwrap_or_default();
        for entry in entries.into_iter().flatten() {
            if let Some(Entry::Run(run)) = self.entries.get_mut(entry) {
                run.apply(RunEvent::Finished {
                    success: false,
                    exit_code: None,
                });
            }
        }
    }

    fn running_cancel_requested(&mut self) -> Result<bool> {
        while event::poll(Duration::ZERO)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if key.code == KeyCode::Esc {
                        return Ok(true);
                    }
                    if key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL {
                        self.quit = true;
                        return Ok(true);
                    }
                }
                // The run loop redraws on every tick, so the new size reaches the
                // screen without a redraw here.
                Event::Resize(columns, rows) => self.resize((columns, rows)),
                _ => {}
            }
        }
        Ok(false)
    }

    async fn open_latest_session(
        &mut self,
        requested: Option<ProviderId>,
        terminal: &mut DefaultTerminal,
    ) {
        let index = self
            .provider_sessions
            .iter()
            .rposition(|session| requested.is_none_or(|provider| session.provider == provider));
        let Some(index) = index else {
            self.status_card(
                "Provider session",
                requested.map_or_else(
                    || "No completed provider session is available yet.".into(),
                    |provider| format!("No completed {provider} session is available yet."),
                ),
            );
            return;
        };
        self.session_selection = index;
        self.open_session_at(index, terminal).await;
    }

    async fn open_session_at(&mut self, index: usize, terminal: &mut DefaultTerminal) {
        let Some(session) = self.provider_sessions.get(index).cloned() else {
            return;
        };
        let Some(native_id) = session.native_id.as_deref() else {
            self.status_card(
                "Provider session unavailable",
                format!(
                    "{} did not expose a resumable ID for “{}”.",
                    session.provider, session.title
                ),
            );
            return;
        };
        let spec = match self.orchestrator.resume_session(
            session.provider,
            native_id,
            &session.model.id,
            &session.model.display_name,
        ) {
            Ok(spec) => spec,
            Err(error) => {
                self.status_card("Provider session unavailable", format!("{error:#}"));
                return;
            }
        };
        if spec.provider == ProviderId::Gemini && self.gemini_resume_supported == Some(false) {
            self.provider_sessions[index].status = "resume unsupported".into();
            self.status_card(
                "Provider session unavailable",
                "The installed Gemini CLI does not support exact session resume. Upgrade Gemini CLI, then run `ducky providers doctor`.",
            );
            return;
        }
        if spec.provider == ProviderId::Claude
            && !self
                .prepared_session
                .as_ref()
                .is_some_and(|prepared| prepared.matches(spec.provider, native_id))
        {
            self.prewarm_session(index);
        }
        self.provider_sessions[index].status = "interactive".into();
        self.status = format!("resuming {} session", spec.provider);
        // Keep Ducky's alternate screen visible during the provider's cold start.
        // The native CLI inherits the same TTY and replaces this screen with its
        // first render, avoiding a flash of the underlying shell in between.
        let _ = terminal.draw(|frame| self.draw(frame));

        let result = if self
            .prepared_session
            .as_ref()
            .is_some_and(|prepared| prepared.matches(spec.provider, native_id))
        {
            let mut prepared = self
                .prepared_session
                .take()
                .expect("prepared session exists");
            prepared.interact()
        } else {
            launch_native_session(&spec, &self.cwd).await
        };

        match result {
            Ok(status) if status.success() => {
                self.provider_sessions[index].status = "complete".into();
                self.status = format!("returned from {} session", spec.provider);
                self.status_card(
                    "Provider session closed",
                    format!(
                        "Returned from “{}” in {} / {}.",
                        session.title, spec.provider, spec.model.display_name
                    ),
                );
            }
            Ok(status) => {
                self.provider_sessions[index].status = "failed".into();
                self.status = "provider session failed".into();
                self.status_card(
                    "Provider session failed",
                    format!("{} exited with {:?}.", spec.provider, status.code()),
                );
            }
            Err(error) => {
                self.provider_sessions[index].status = "failed".into();
                self.status = "provider session failed".into();
                self.status_card(
                    "Provider session failed",
                    format!("Could not launch {}: {error:#}", spec.provider),
                );
            }
        }
        if session.provider == ProviderId::Claude {
            self.prewarm_session(index);
        }
        self.resume_ducky_screen(terminal);
    }

    fn resume_ducky_screen(&self, terminal: &mut DefaultTerminal) {
        // Never leave the alternate screen here: doing so exposes the shell for
        // a frame. Hold terminal rendering while Ducky reasserts raw/alternate
        // mode and paints its complete replacement frame.
        let mut stdout = std::io::stdout();
        let _ = execute!(stdout, BeginSynchronizedUpdate);
        *terminal = ratatui::init();
        for _ in 0..8 {
            if !event::poll(Duration::ZERO).unwrap_or(false) {
                break;
            }
            let _ = event::read();
        }
        let _ = terminal.draw(|frame| self.draw(frame));
        let _ = execute!(stdout, EndSynchronizedUpdate);
    }

    fn prewarm_session(&mut self, index: usize) {
        let Some(session) = self.provider_sessions.get(index).cloned() else {
            return;
        };
        let Some(native_id) = session.native_id.as_deref() else {
            return;
        };
        if session.provider != ProviderId::Claude {
            self.prepared_session = None;
            return;
        }
        if self
            .prepared_session
            .as_ref()
            .is_some_and(|prepared| prepared.matches(session.provider, native_id))
        {
            return;
        }
        let Ok(spec) = self.orchestrator.resume_session(
            session.provider,
            native_id,
            &session.model.id,
            &session.model.display_name,
        ) else {
            return;
        };
        let size = crossterm::terminal::size().unwrap_or((80, 24));
        match PreparedNativeSession::spawn(&spec, native_id, &self.cwd, size) {
            Ok(prepared) => self.prepared_session = Some(prepared),
            Err(error) => {
                self.prepared_session = None;
                self.status = format!("Claude prewarm unavailable: {error:#}");
            }
        }
    }

    /// `/resume [provider]`: open the picker over the transcript and start
    /// listing chats. The scan runs off the UI thread, so a large provider
    /// history never blocks input.
    fn open_resume_picker(&mut self, provider: Option<ProviderId>) {
        self.panel = None;
        let picker = ResumePicker::loading(provider, self.cwd.clone());
        self.scan_history(picker.scope());
        self.resume_picker = Some(picker);
        self.status = "listing chats".into();
    }

    fn scan_history(&mut self, scope: HistoryScope) {
        if let Some(scan) = self.history_scan.take() {
            scan.abort();
        }
        self.history_scan = Some(tokio::task::spawn_blocking(move || {
            HistoryIndex::from_home().list(&scope, HISTORY_LIMIT_PER_PROVIDER)
        }));
    }

    async fn finish_history_scan(&mut self) -> bool {
        let Some(scan) = self.history_scan.as_ref() else {
            return false;
        };
        if !scan.is_finished() {
            return false;
        }
        let scan = self.history_scan.take().expect("scan exists");
        let Some(picker) = self.resume_picker.as_mut() else {
            return false;
        };
        match scan.await {
            Ok(chats) => {
                self.status = format!("{} chat(s) available", chats.len());
                picker.present(chats);
            }
            Err(error) if error.is_cancelled() => return false,
            Err(error) => picker.fail(format!("could not read provider history: {error}")),
        }
        true
    }

    async fn resume_key(&mut self, key: KeyEvent) {
        let Some(picker) = self.resume_picker.as_mut() else {
            return;
        };
        match picker.handle_key(key) {
            PickerAction::Close => {
                self.resume_picker = None;
                if let Some(scan) = self.history_scan.take() {
                    scan.abort();
                }
                self.status = "ready".into();
            }
            PickerAction::Rescan(scope) => self.scan_history(scope),
            PickerAction::Restore(chat) => {
                self.resume_picker = None;
                self.restore_chat(*chat).await;
            }
            PickerAction::Ignored | PickerAction::Redraw => {}
        }
    }

    /// Replace the Ducky transcript with a provider's stored conversation and
    /// point the next prompt at it.
    async fn restore_chat(&mut self, chat: ChatSummary) {
        let loaded = tokio::task::spawn_blocking({
            let chat = chat.clone();
            move || HistoryIndex::from_home().load(&chat)
        })
        .await;
        let transcript = match loaded {
            Ok(Ok(transcript)) => transcript,
            Ok(Err(error)) => {
                self.status_card(
                    "Chat unavailable",
                    format!("Could not read the {} chat: {error:#}", chat.provider),
                );
                return;
            }
            Err(error) => {
                self.status_card(
                    "Chat unavailable",
                    format!("Loading was cancelled: {error}"),
                );
                return;
            }
        };

        // A prewarmed process belongs to whichever chat was selected before.
        self.prepared_session = None;
        self.entries.clear();
        self.session_input_tokens = 0;
        self.session_output_tokens = 0;
        for message in &transcript.messages {
            self.entries.push(match message.role {
                ChatRole::User => Entry::User(message.text.clone()),
                // A restored turn is prose and nothing else: the provider's
                // store keeps what was said, not the tools or sub-agents that
                // produced it, and it does not record which model wrote it.
                // Ducky shows what it has rather than inventing a tree.
                ChatRole::Assistant => Entry::Run(Box::new(AgentRun::restored(
                    chat.provider,
                    message.text.clone(),
                ))),
            });
        }

        let continuable = self.can_continue(chat.provider);
        let model = self.restored_model(chat.provider);
        self.active_provider = Some(chat.provider);
        self.active_model = None;
        self.reviewer_model = None;
        self.select_session(&chat, model, continuable);
        self.resume_target = continuable.then(|| ResumeTarget {
            provider: chat.provider,
            session_id: chat.native_id.clone(),
        });

        let mut notes = vec![format!(
            "Restored {} turn(s) from {} · {}",
            transcript.messages.len(),
            provider_title(chat.provider),
            chat.title
        )];
        if transcript.truncated {
            notes.push(format!(
                "Only the most recent turns are shown. {} still holds the whole conversation.",
                provider_title(chat.provider)
            ));
        }
        notes.push(if continuable {
            "Your next message continues this conversation in the provider, which supplies its own context. Enter on the chat below opens it in the provider's own CLI.".into()
        } else {
            format!(
                "The installed {} CLI cannot continue a conversation non-interactively, so your next message would start a new one. Press Enter on the chat below to continue it in {}'s own CLI instead.",
                provider_title(chat.provider),
                provider_title(chat.provider)
            )
        });
        self.status_card("Chat restored", notes.join("\n"));
        self.status = format!("resumed {} chat", chat.provider);
        self.activity = format!(
            "Primary: {} · restored conversation  ·  Sub-agents: {}",
            chat.provider,
            if self.subagents { "enabled" } else { "off" }
        );
        if chat.provider == ProviderId::Claude {
            self.prewarm_session(self.session_selection);
        }
    }

    /// Whether a prompt can continue this provider's conversation without an
    /// interactive terminal. Gemini only gained an exact `--resume` recently, so
    /// an older installation is reported rather than silently starting a new
    /// conversation under the restored transcript.
    fn can_continue(&self, provider: ProviderId) -> bool {
        provider != ProviderId::Gemini || self.gemini_resume_supported == Some(true)
    }

    /// The model a continued turn would use. The provider's store does not say
    /// which model produced the restored turns, so this is the current selection
    /// mapped onto the chat's provider, never a claim about its history.
    fn restored_model(&self, provider: ProviderId) -> ModelIdentity {
        let tier = self.selection.tier().unwrap_or(ModelTier::Balanced);
        self.catalog
            .resolve(&SelectionMode::Provider { provider, tier }, provider)
            .map(|model| ModelIdentity {
                id: model.id,
                display_name: model.display_name,
            })
            .unwrap_or_else(|_| ModelIdentity {
                id: String::new(),
                display_name: "model pending".into(),
            })
    }

    /// Put the chat on the session strip, reusing its entry when it is already
    /// there so resuming the same conversation twice does not duplicate it.
    fn select_session(&mut self, chat: &ChatSummary, model: ModelIdentity, continuable: bool) {
        let entry = ProviderSessionEntry {
            provider: chat.provider,
            native_id: Some(chat.native_id.clone()),
            title: compact_title(&chat.title, 28),
            status: if continuable { "restored" } else { "read-only" }.into(),
            effort: self.effort_label(),
            model,
        };
        let existing = self.provider_sessions.iter().position(|session| {
            session.provider == chat.provider
                && session.native_id.as_deref() == Some(chat.native_id.as_str())
        });
        match existing {
            Some(index) => {
                self.provider_sessions[index] = entry;
                self.session_selection = index;
            }
            None => {
                self.provider_sessions.push(entry);
                self.session_selection = self.provider_sessions.len() - 1;
            }
        }
    }

    fn panel_key(&mut self, key: KeyEvent) {
        let Some(panel) = self.panel.as_mut() else {
            return;
        };
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.panel = None,
            KeyCode::Char('r') => self.refresh_status(),
            // Shift+arrows move within a tab's sections; plain arrows move tabs.
            KeyCode::Left if shift => panel.cycle_section(-1),
            KeyCode::Right if shift => panel.cycle_section(1),
            KeyCode::Char('s') => panel.cycle_section(1),
            KeyCode::Tab | KeyCode::Right => panel.cycle_tab(1),
            KeyCode::BackTab | KeyCode::Left => panel.cycle_tab(-1),
            KeyCode::Up | KeyCode::Char('k') => panel.scroll_by(-1),
            KeyCode::Down | KeyCode::Char('j') => panel.scroll_by(1),
            KeyCode::PageUp => panel.scroll_by(-10),
            KeyCode::PageDown => panel.scroll_by(10),
            KeyCode::Home => panel.scroll.set(0),
            KeyCode::End => panel.scroll_to_end(),
            KeyCode::Char(digit @ '1'..='5') => {
                let index = digit.to_digit(10).unwrap_or(1) as usize - 1;
                panel.select(Tab::ALL[index.min(Tab::ALL.len() - 1)]);
            }
            _ => {}
        }
    }

    /// `/routing` inspects or overrides the provider-selection policy for this
    /// session. The configured policy in `config.toml` stays the default.
    fn routing_command(&mut self, args: &[&str]) {
        let policy = self.orchestrator.provider_policy();
        let updated = match args {
            [] => {
                self.status_card("Routing policy", self.routing_report(&policy));
                return;
            }
            ["reset"] | ["auto"] => {
                self.orchestrator.set_provider_policy(None);
                self.status = format!(
                    "routing policy restored to {}",
                    self.orchestrator.provider_policy().strategy
                );
                return;
            }
            ["limit", value] => match parse_percent(value) {
                Ok(limit) => ProviderPolicy {
                    max_quota_used_percent: limit,
                    ..policy
                },
                Err(error) => {
                    self.status = error;
                    return;
                }
            },
            ["prefer", rest @ ..] => match parse_providers(rest) {
                Ok(prefer) => ProviderPolicy { prefer, ..policy },
                Err(error) => {
                    self.status = error;
                    return;
                }
            },
            ["avoid", rest @ ..] => match parse_providers(rest) {
                Ok(avoid) => ProviderPolicy { avoid, ..policy },
                Err(error) => {
                    self.status = error;
                    return;
                }
            },
            ["unknown", value] => match value.parse::<UnknownQuota>() {
                Ok(unknown_quota) => ProviderPolicy {
                    unknown_quota,
                    ..policy
                },
                Err(error) => {
                    self.status = error.to_string();
                    return;
                }
            },
            [value] => match value.parse::<RoutingStrategy>() {
                Ok(strategy) => ProviderPolicy { strategy, ..policy },
                Err(error) => {
                    self.status = error.to_string();
                    return;
                }
            },
            _ => {
                self.status =
                    "usage: /routing [capability|quota-aware|preserve-quota|limit <pct>|prefer <providers>|avoid <providers>|unknown <assumption>|reset]"
                        .into();
                return;
            }
        };
        self.status = format!("routing policy: {}", updated.summary());
        self.orchestrator.set_provider_policy(Some(updated));
    }

    /// The policy plus the quota it is currently working from, so the numbers
    /// behind a routing decision are visible.
    fn routing_report(&self, policy: &ProviderPolicy) -> String {
        let mut lines = vec![
            format!("Strategy         {}", policy.strategy),
            format!(
                "Quota limit      {}",
                policy
                    .max_quota_used_percent
                    .map_or_else(|| "none".into(), |limit| format!("{limit:.0}% used"))
            ),
            format!("Unknown quota    {}", policy.unknown_quota),
            format!(
                "Prefer           {}",
                provider_list(&policy.prefer, "no preference")
            ),
            format!("Avoid            {}", provider_list(&policy.avoid, "none")),
        ];
        if !policy.tier_providers.is_empty() {
            for (tier, providers) in &policy.tier_providers {
                lines.push(format!(
                    "{:<17}{}",
                    format!("{tier} tier"),
                    provider_list(providers, "none")
                ));
            }
        }
        lines.push(String::new());
        let quota = self.orchestrator.quota_snapshot();
        lines.push("Quota in routing".into());
        for provider in ProviderId::ALL {
            lines.push(format!(
                "  {provider:<14}{}",
                quota
                    .used_percent(provider)
                    .map_or_else(|| "unknown".into(), |used| format!("{used:.0}% used"))
            ));
        }
        lines.push(String::new());
        lines.push(
            "A /use or /model lock always wins; the policy only shapes automatic routing.".into(),
        );
        lines.join("\n")
    }

    fn open_panel(&mut self, tab: Tab) {
        match self.panel.as_mut() {
            Some(panel) => panel.select(tab),
            None => self.panel = Some(Panel::new(tab)),
        }
    }
    fn refresh_status(&mut self) {
        self.reload_usage();
        if self.status_refresh.is_some() {
            self.status = "provider status refresh already running".into();
            return;
        }
        self.status = "refreshing provider status".into();
        let statuses = self.orchestrator.spawn_statuses();
        if self.gemini_resume_probe.is_none() {
            self.gemini_resume_probe = Some(self.orchestrator.spawn_gemini_resume_support());
        }
        self.status_refresh = Some(tokio::spawn(async move {
            let (statuses, quota) = tokio::join!(statuses, native_usage::probe_all());
            (statuses.unwrap_or_default(), quota)
        }));
    }
    async fn finish_status_refresh(&mut self) -> bool {
        let Some(refresh) = self.status_refresh.as_ref() else {
            return false;
        };
        if !refresh.is_finished() {
            return false;
        }
        let refresh = self.status_refresh.take().expect("refresh exists");
        match refresh.await {
            Ok((statuses, quota)) => {
                self.provider_statuses = statuses;
                for (provider, metadata) in quota {
                    self.quota.insert(provider, metadata);
                }
                // Routing consumes the same observed quota the panel draws.
                self.orchestrator.update_quota(&self.quota);
                self.status_refreshed_at = Some(Instant::now());
                self.status = "status refreshed".into();
            }
            Err(error) => self.status = format!("status refresh failed: {error}"),
        }
        true
    }
    async fn finish_gemini_resume_probe(&mut self) -> bool {
        let Some(probe) = self.gemini_resume_probe.as_ref() else {
            return false;
        };
        if !probe.is_finished() {
            return false;
        }
        let probe = self.gemini_resume_probe.take().expect("probe exists");
        if let Ok(supported) = probe.await {
            self.gemini_resume_supported = supported;
        }
        false
    }
    fn reload_usage(&mut self) {
        match usage::summaries() {
            Ok(rows) => {
                self.observed_usage = rows.into_iter().map(|row| (row.provider, row)).collect();
            }
            Err(error) => self.status = format!("usage unavailable: {error}"),
        }
    }
    fn parse_model(&self, value: &str) -> Option<(ProviderId, String)> {
        if let Some((provider, id)) = value.split_once('/') {
            Some((provider.parse().ok()?, id.into()))
        } else {
            let matches = ProviderId::ALL
                .into_iter()
                .filter_map(|p| {
                    self.catalog
                        .resolve_direct(p, value)
                        .map(|m| (p, m.id.clone()))
                })
                .collect::<Vec<_>>();
            (matches.len() == 1).then(|| matches[0].clone())
        }
    }
    fn selection_label(&self) -> String {
        match &self.selection {
            SelectionMode::Auto { tier } => format!("Auto · {tier}"),
            SelectionMode::Provider { provider, tier } => format!("{provider} · {tier}"),
            SelectionMode::Model { provider, model_id } => format!(
                "{provider} · {}",
                crate::models::display_model_name(*provider, model_id)
            ),
        }
    }
    fn spinner(&self) -> &'static str {
        const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let elapsed = self
            .active_run
            .as_ref()
            .map(|run| run.started_at.elapsed().as_millis())
            .unwrap_or_default();
        FRAMES[(elapsed / 100) as usize % FRAMES.len()]
    }
    fn footer_provider(&self) -> Option<ProviderId> {
        self.active_run
            .as_ref()
            .and_then(|run| match run.phase {
                RunPhase::Routing => None,
                RunPhase::Working { provider, .. } => Some(provider),
            })
            .or_else(|| self.selection.provider())
            .or(self.active_provider)
    }
    fn footer_model(&self) -> String {
        if let Some(run) = &self.active_run {
            return match &run.phase {
                RunPhase::Routing => "model pending".into(),
                RunPhase::Working { model, .. } => model.clone(),
            };
        }
        match &self.selection {
            SelectionMode::Model { provider, model_id } => {
                crate::models::display_model_name(*provider, model_id)
            }
            _ => self
                .active_model
                .as_ref()
                .map(|model| model.display_name.clone())
                .unwrap_or_else(|| "model pending".into()),
        }
    }
    fn effort_label(&self) -> String {
        self.selection
            .tier()
            .map(|tier| tier.to_string())
            .unwrap_or_else(|| "Direct".into())
    }
    fn quota_left_label(&self, provider: Option<ProviderId>) -> String {
        provider
            .and_then(|provider| self.quota.get(&provider))
            .and_then(|metadata| {
                metadata
                    .quota_windows
                    .iter()
                    .find_map(|window| window.used_percent)
            })
            .map(|used| format!("{:.0}%", (100.0 - used).clamp(0.0, 100.0)))
            .unwrap_or_else(|| "—".into())
    }
    fn footer_text(&self) -> Text<'static> {
        let provider = self.footer_provider();
        let provider_label = provider
            .map(|provider| provider.to_string())
            .unwrap_or_else(|| "auto".into());
        let limit_name = if provider == Some(ProviderId::Mistral) {
            "context"
        } else {
            "quota"
        };
        Text::from(vec![
            Line::from(vec![
                Span::styled(
                    format!(" {provider_label} / {}", self.footer_model()),
                    Style::default().fg(Color::Cyan),
                ),
                Span::raw(format!(" · effort {}", self.effort_label())),
            ]),
            Line::styled(
                format!(
                    " in {} · out {} · {limit_name} {} left",
                    compact_number(self.session_input_tokens),
                    compact_number(self.session_output_tokens),
                    self.quota_left_label(provider)
                ),
                Style::default().fg(Color::DarkGray),
            ),
        ])
    }
    fn sessions_line(&self) -> Line<'static> {
        if self.provider_sessions.is_empty() {
            return Line::styled(
                " sessions · no resumable provider chat yet",
                Style::default().fg(Color::DarkGray),
            );
        }
        let mut spans = vec![Span::styled(
            if self.composer_focus == ComposerFocus::Sessions {
                " ↑  "
            } else {
                " ↓  "
            },
            Style::default().fg(Color::DarkGray),
        )];
        for (index, _) in self.provider_sessions.iter().enumerate() {
            let selected = index == self.session_selection;
            let label = if selected { "●" } else { "○" };
            let style = if selected && self.composer_focus == ComposerFocus::Sessions {
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else if selected {
                Style::default().fg(Color::Gray)
            } else {
                Style::default().fg(Color::DarkGray)
            };
            spans.push(Span::styled(label, style));
            spans.push(Span::raw(" "));
        }
        let session = &self.provider_sessions[self.session_selection];
        let session_status = self
            .prepared_session
            .as_ref()
            .filter(|prepared| {
                session
                    .native_id
                    .as_deref()
                    .is_some_and(|native_id| prepared.matches(session.provider, native_id))
            })
            .map_or(session.status.as_str(), |prepared| {
                if prepared.ready() { "ready" } else { "warming" }
            });
        spans.extend([
            Span::styled(
                format!(" {}", session.title),
                Style::default().fg(Color::Cyan),
            ),
            Span::raw(format!(
                " · {} · {} · {}",
                session_status,
                session.effort,
                provider_title(session.provider)
            )),
            Span::styled(
                if self.composer_focus == ComposerFocus::Sessions {
                    "   ←/→ choose · Enter resume"
                } else {
                    ""
                },
                Style::default().fg(Color::DarkGray),
            ),
        ]);
        Line::from(spans)
    }
    fn suggestions(&self) -> Vec<Suggestion> {
        let input = self.input.trim_start();
        if !input.starts_with('/') {
            return vec![];
        }
        let mut parts = input.splitn(2, ' ');
        let command = parts.next().unwrap_or("");
        let arg = parts.next();
        if arg.is_none() {
            return COMMANDS
                .iter()
                .filter(|(name, _)| name.starts_with(command))
                .map(|(name, desc)| Suggestion {
                    value: (*name).into(),
                    description: (*desc).into(),
                })
                .collect();
        }
        let prefix = arg.unwrap_or("").trim();
        match command {
            "/use" => ["auto", "claude", "codex", "gemini", "mistral"]
                .into_iter()
                .filter(|v| v.starts_with(prefix))
                .map(|v| Suggestion {
                    value: format!("{command} {v}"),
                    description: "Provider selection".into(),
                })
                .collect(),
            "/session" => ProviderId::ALL
                .into_iter()
                .map(|provider| provider.to_string())
                .filter(|provider| provider.starts_with(prefix))
                .map(|provider| Suggestion {
                    value: format!("/session {provider}"),
                    description: "Resume the latest matching Ducky chat".into(),
                })
                .collect(),
            "/resume" => ProviderId::ALL
                .into_iter()
                .map(|provider| provider.to_string())
                .filter(|provider| provider.starts_with(prefix))
                .map(|provider| Suggestion {
                    value: format!("/resume {provider}"),
                    description: "Restore a stored chat from this provider".into(),
                })
                .collect(),
            "/tier" => ["frontier", "balanced", "fast"]
                .into_iter()
                .filter(|v| v.starts_with(prefix))
                .map(|v| Suggestion {
                    value: format!("/tier {v}"),
                    description: "Model capability tier".into(),
                })
                .collect(),
            "/agents" => ["auto", "on", "off"]
                .into_iter()
                .filter(|v| v.starts_with(prefix))
                .map(|v| Suggestion {
                    value: format!("/agents {v}"),
                    description: "Sub-agent policy".into(),
                })
                .collect(),
            "/usage" => ProviderId::ALL
                .into_iter()
                .map(|p| p.to_string())
                .filter(|v| v.starts_with(prefix))
                .map(|v| Suggestion {
                    value: format!("/usage {v}"),
                    description: "Provider usage".into(),
                })
                .collect(),
            "/model" => std::iter::once(Suggestion {
                value: "/model auto".into(),
                description: "Automatic model selection".into(),
            })
            .chain(ProviderId::ALL.into_iter().flat_map(|p| {
                self.catalog.entries(p).iter().map(move |m| Suggestion {
                    value: format!("/model {p}/{}", m.id),
                    description: format!("{} · {}", m.tier, m.display_name),
                })
            }))
            .filter(|s| {
                s.value
                    .strip_prefix("/model ")
                    .unwrap_or("")
                    .starts_with(prefix)
            })
            .collect(),
            _ => vec![],
        }
    }
    fn apply_completion(&mut self, suggestions: &[Suggestion]) {
        if let Some(item) =
            suggestions.get(self.completion.min(suggestions.len().saturating_sub(1)))
        {
            self.input = item.value.clone();
            if matches!(
                item.value.as_str(),
                "/use" | "/model" | "/tier" | "/agents" | "/usage" | "/session"
            ) {
                self.input.push(' ')
            }
            self.cursor = self.input.chars().count();
            self.completion = 0;
        }
    }
    fn is_complete_command(&self) -> bool {
        COMMANDS.iter().any(|(name, _)| *name == self.input.trim()) || self.input.contains(' ')
    }
    fn insert(&mut self, ch: char) {
        let byte = char_byte(&self.input, self.cursor);
        self.input.insert(byte, ch);
        self.cursor += 1;
        self.completion = 0
    }
    fn backspace(&mut self) {
        if self.cursor > 0 {
            let a = char_byte(&self.input, self.cursor - 1);
            let b = char_byte(&self.input, self.cursor);
            self.input.replace_range(a..b, "");
            self.cursor -= 1
        }
    }
    fn delete(&mut self) {
        if self.cursor < self.input.chars().count() {
            let a = char_byte(&self.input, self.cursor);
            let b = char_byte(&self.input, self.cursor + 1);
            self.input.replace_range(a..b, "");
        }
    }
    fn status_card(&mut self, title: impl Into<String>, body: impl Into<String>) {
        let title = title.into();
        let body = body.into();
        self.entries.push(Entry::Status(format!("{title}\n{body}")));
        self.scroll = ScrollState::Follow;
    }
    fn context_prompt(&self, latest: &str) -> String {
        let prior = self
            .entries
            .iter()
            .rev()
            .skip(1)
            .take(10)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .filter_map(|entry| match entry {
                Entry::User(text) => Some(format!("User: {text}")),
                // The primary's own answer is the conversation. A sub-agent's
                // working notes are not, and neither is the reviewer's critique
                // — replaying either as if the assistant had said it would
                // corrupt the context the provider is given.
                Entry::Run(run) if run.role == RunRole::Primary => {
                    Some(format!("Assistant: {}", run.root.text()))
                }
                Entry::Run(_) | Entry::Status(_) => None,
            })
            .collect::<Vec<_>>();
        if prior.is_empty() {
            latest.into()
        } else {
            format!(
                "{}\n\n{}\nUser: {latest}",
                crate::history::TRANSCRIPT_PREAMBLE,
                prior.join("\n")
            )
        }
    }

    fn draw(&self, frame: &mut Frame) {
        let area = frame.area();
        if let Some(dialog) = &self.trust_dialog {
            let dialog_area = panel_area(area);
            let above = Rect {
                height: dialog_area.y.saturating_sub(area.y),
                ..area
            };
            if above.height > 0 {
                self.draw_transcript(frame, above);
            }
            return self.draw_trust_dialog(frame, dialog, dialog_area);
        }
        if let Some(picker) = &self.resume_picker {
            // The picker replaces the composer half exactly as a panel does, so
            // the tail of the current conversation stays readable above it.
            let picker_area = panel_area(area);
            let above = Rect {
                height: picker_area.y.saturating_sub(area.y),
                ..area
            };
            if above.height > 0 {
                self.draw_transcript(frame, above);
            }
            return self.draw_resume_picker(frame, picker, picker_area);
        }
        let Some(panel) = &self.panel else {
            return self.draw_chat(frame);
        };
        // The panel takes over the composer's half of the screen and the
        // transcript keeps the rest, so the tail of the conversation stays
        // readable above it rather than being hidden behind it.
        let panel = (panel, panel_area(area));
        let above = Rect {
            height: panel.1.y.saturating_sub(area.y),
            ..area
        };
        if above.height > 0 {
            self.draw_transcript(frame, above);
        }
        self.draw_panel(frame, panel.0, panel.1);
    }
    /// The transcript follows the bottom of the conversation, so it shows the
    /// latest lines whatever height it is given.
    fn draw_transcript(&self, frame: &mut Frame, area: Rect) {
        let area = area.inner(Margin {
            horizontal: 1,
            vertical: 0,
        });
        let transcript = Paragraph::new(self.transcript()).wrap(Wrap { trim: false });
        let maximum_scroll = wrapped_height(&transcript, area.width).saturating_sub(area.height);
        let scroll_offset = self.scroll.offset(maximum_scroll);
        frame.render_widget(transcript.scroll((scroll_offset, 0)), area);
    }

    fn transcript(&self) -> Text<'static> {
        let mut transcript = Text::default();
        for entry in &self.entries {
            match entry {
                Entry::Status(text) => {
                    let mut lines = text.lines();
                    let title = lines.next().unwrap_or("Status");
                    transcript.push_line(Line::styled(
                        format!("┌─ {title} ─"),
                        Style::default().fg(Color::Yellow),
                    ));
                    for line in lines {
                        transcript.push_line(Line::styled(
                            format!("│ {line}"),
                            Style::default().fg(Color::DarkGray),
                        ))
                    }
                    transcript.push_line(Line::styled(
                        "└────────",
                        Style::default().fg(Color::Yellow),
                    ));
                }
                Entry::User(text) => {
                    transcript.push_line(Line::styled(
                        "you",
                        Style::default()
                            .fg(Color::Green)
                            .add_modifier(Modifier::BOLD),
                    ));
                    for line in text.lines() {
                        transcript.push_line(Line::raw(line.to_owned()));
                    }
                }
                Entry::Run(run) => draw_run(run, self.details, self.spinner(), &mut transcript),
            }
            transcript.push_line("");
        }
        // Once a provider is running, the run draws its own live header and
        // spinner in the transcript above, so there is nothing to add here.
        // Routing happens before any run exists, and is the one moment Ducky has
        // to speak for itself.
        if let Some(run) = &self.active_run
            && run.phase == RunPhase::Routing
        {
            transcript.push_line(Line::styled(
                "ducky",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ));
            transcript.push_line(Line::from(vec![
                Span::styled(
                    format!("{} ", self.spinner()),
                    Style::default().fg(Color::Cyan),
                ),
                Span::styled(
                    "Routing · checking providers and choosing a model",
                    Style::default().add_modifier(Modifier::BOLD),
                ),
            ]));
            transcript.push_line(Line::styled(
                format!(
                    "  {} · Esc to cancel",
                    format_elapsed(run.started_at.elapsed())
                ),
                Style::default().fg(Color::DarkGray),
            ));
            transcript.push_line("");
        }
        transcript
    }

    fn draw_chat(&self, frame: &mut Frame) {
        let area = frame.area();
        let suggestions = if self.active_run.is_some() {
            Vec::new()
        } else {
            self.suggestions()
        };
        // Every row below the transcript is optional. Give them up in order,
        // widest-value-last, rather than letting the composer be clipped.
        let composer_height = self.composer_height(area.width);
        let metrics_height = if area.height >= composer_height + 8 {
            2
        } else {
            0
        };
        let sessions_height = if area.height >= composer_height + 6 {
            1
        } else {
            0
        };
        let fixed = composer_height + metrics_height + sessions_height;
        let popup_budget = area
            .height
            .saturating_sub(fixed + MINIMUM_TRANSCRIPT_HEIGHT);
        let popup_height = if suggestions.is_empty() {
            0
        } else {
            ((suggestions.len().min(5) + 2) as u16).min(popup_budget)
        };
        let popup_height = if popup_height < 3 { 0 } else { popup_height };
        let [body, popup, input, metrics, sessions] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(popup_height),
            Constraint::Length(composer_height),
            Constraint::Length(metrics_height),
            Constraint::Length(sessions_height),
        ])
        .areas(area);
        self.draw_transcript(frame, body);
        if !suggestions.is_empty() {
            frame.render_widget(Clear, popup);
            let items = suggestions
                .iter()
                .map(|s| {
                    ListItem::new(Line::from(vec![
                        Span::styled(format!("{:<26}", s.value), Style::default().fg(Color::Cyan)),
                        Span::raw(&s.description),
                    ]))
                })
                .collect::<Vec<_>>();
            let mut state = ListState::default()
                .with_selected(Some(self.completion.min(suggestions.len() - 1)));
            frame.render_stateful_widget(
                List::new(items)
                    .block(Block::default().borders(Borders::ALL).title(" commands "))
                    .highlight_symbol("› ")
                    .highlight_style(
                        Style::default()
                            .bg(Color::DarkGray)
                            .add_modifier(Modifier::BOLD),
                    ),
                popup,
                &mut state,
            );
        }
        let input_title = if self.active_run.is_some() {
            " waiting "
        } else {
            " message "
        };
        // The composer wraps on exact character boundaries so the cursor lands
        // where the text does at any width; word wrapping would desynchronize them.
        let columns = composer_columns(input.width);
        let rows = wrap_columns(&self.input, columns);
        let visible = COMPOSER_MAXIMUM_ROWS.min(input.height.saturating_sub(2).max(1) as usize);
        let cursor_row = self.cursor / usize::from(columns);
        let first = cursor_row.saturating_sub(visible.saturating_sub(1));
        let text = rows
            .iter()
            .skip(first)
            .take(visible)
            .map(|row| Line::raw(row.clone()))
            .collect::<Vec<_>>();
        frame.render_widget(
            Paragraph::new(text).block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(input_title)
                    .padding(Padding::horizontal(1)),
            ),
            input,
        );
        if self.active_run.is_none() && self.composer_focus == ComposerFocus::Input {
            let column = (self.cursor % usize::from(columns)) as u16;
            let row = (cursor_row - first) as u16;
            frame.set_cursor_position((
                (input.x + 2 + column).min(input.right().saturating_sub(2)),
                (input.y + 1 + row).min(input.bottom().saturating_sub(2)),
            ));
        }
        if metrics.height > 0 {
            frame.render_widget(Paragraph::new(self.footer_text()), metrics);
        }
        if sessions.height > 0 {
            frame.render_widget(Paragraph::new(self.sessions_line()), sessions);
        }
    }

    fn composer_height(&self, width: u16) -> u16 {
        composer_height(self.input.chars().count(), width)
    }
    fn draw_trust_dialog(&self, frame: &mut Frame, dialog: &TrustDialog, area: Rect) {
        frame.render_widget(Clear, area);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Yellow))
            .title(Span::styled(
                " Trust this directory? ",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ))
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let [body, remember, buttons, footer] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(2),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);

        frame.render_widget(
            Paragraph::new(dialog.request.body())
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(Color::Gray)),
            body,
        );

        let checkbox = if dialog.remember { "[x]" } else { "[ ]" };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    format!("{checkbox} "),
                    Style::default().fg(if dialog.remember {
                        Color::Yellow
                    } else {
                        Color::DarkGray
                    }),
                ),
                Span::styled(
                    "Don't ask again for this directory",
                    Style::default().fg(Color::Gray),
                ),
            ])),
            remember,
        );

        frame.render_widget(
            Paragraph::new(Line::from(vec![
                button(" Yes, trust it ", dialog.trust, Color::Yellow),
                Span::raw("   "),
                button(" No ", !dialog.trust, Color::Cyan),
            ])),
            buttons,
        );

        frame.render_widget(
            Paragraph::new(Line::styled(
                "←/→ choose · Space toggles · Enter confirms · y/n answers · Esc declines",
                Style::default().fg(Color::DarkGray),
            )),
            footer,
        );
    }

    fn draw_resume_picker(&self, frame: &mut Frame, picker: &ResumePicker, area: Rect) {
        frame.render_widget(Clear, area);
        if area.width < MINIMUM_PANEL_WIDTH || area.height < MINIMUM_PANEL_HEIGHT {
            frame.render_widget(
                Paragraph::new("Terminal too small to restore a chat. Esc to close.")
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(Color::Yellow)),
                area,
            );
            return;
        }
        let scope = if picker.directory_only() {
            "this directory"
        } else {
            "every directory"
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan))
            .title(Span::styled(
                format!(
                    " Restore a chat · {} · {scope} ",
                    picker.provider().map_or("all providers", provider_title)
                ),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ))
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let [search, content, footer] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(inner);

        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("Search ", Style::default().fg(Color::DarkGray)),
                Span::raw(picker.filter().to_owned()),
                Span::styled("▏", Style::default().fg(Color::Cyan)),
            ])),
            search,
        );

        let chats = picker.visible();
        if let Some(error) = picker.error() {
            frame.render_widget(
                Paragraph::new(error.to_owned())
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(Color::Yellow)),
                content,
            );
        } else if picker.loading_now() {
            frame.render_widget(
                Paragraph::new(format!("{} reading provider history…", self.spinner()))
                    .style(Style::default().fg(Color::DarkGray)),
                content,
            );
        } else if chats.is_empty() {
            frame.render_widget(
                Paragraph::new(
                    "No stored chat matches. Ctrl-A widens the search to every directory.",
                )
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(Color::DarkGray)),
                content,
            );
        } else {
            let items = chats
                .iter()
                .map(|chat| ListItem::new(chat_row(chat, content.width, picker.directory_only())))
                .collect::<Vec<_>>();
            let mut state = ListState::default().with_selected(Some(picker.selection()));
            frame.render_stateful_widget(
                List::new(items).highlight_style(
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                content,
                &mut state,
            );
        }

        frame.render_widget(
            Paragraph::new(Span::styled(
                "↑/↓ select · Enter restore · Ctrl-A scope · type to filter · Esc close",
                Style::default().fg(Color::DarkGray),
            )),
            footer,
        );
    }

    fn draw_panel(&self, frame: &mut Frame, panel: &Panel, area: Rect) {
        frame.render_widget(Clear, area);
        if area.width < MINIMUM_PANEL_WIDTH || area.height < MINIMUM_PANEL_HEIGHT {
            frame.render_widget(
                Paragraph::new("Terminal too small for the panel. Esc to close.")
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(Color::Yellow)),
                area,
            );
            return;
        }
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan))
            .title(Span::styled(
                format!(" Ducky v{} ", env!("CARGO_PKG_VERSION")),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ))
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let sections = panel.tab.sections();
        let section_height = if sections.is_empty() { 0 } else { 2 };
        let [tabs, section_row, content, indicator, footer] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Length(section_height),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);

        frame.render_widget(
            Paragraph::new(tab_row(
                Tab::ALL.iter().map(|tab| tab.title()),
                panel.tab.index(),
            )),
            tabs,
        );
        if !sections.is_empty() {
            frame.render_widget(
                Paragraph::new(tab_row(sections.iter().copied(), panel.section)),
                section_row,
            );
        }

        let text = Paragraph::new(self.panel_text(panel, content.width)).wrap(Wrap { trim: false });
        let maximum_scroll = wrapped_height(&text, content.width).saturating_sub(content.height);
        panel.maximum_scroll.set(maximum_scroll);
        let offset = panel.scroll.get().min(maximum_scroll);
        panel.scroll.set(offset);
        frame.render_widget(text.scroll((offset, 0)), content);

        let hidden_below = maximum_scroll.saturating_sub(offset);
        let mut marks = Vec::new();
        if offset > 0 {
            marks.push(format!("↑ {offset} more above"));
        }
        if hidden_below > 0 {
            marks.push(format!("↓ {hidden_below} more below"));
        }
        frame.render_widget(
            Line::styled(marks.join(" · "), Style::default().fg(Color::DarkGray)),
            indicator,
        );
        frame.render_widget(
            Line::styled(
                panel_hint(!sections.is_empty(), footer.width),
                Style::default().fg(Color::DarkGray),
            ),
            footer,
        );
    }

    fn panel_text(&self, panel: &Panel, width: u16) -> Text<'static> {
        match panel.tab {
            Tab::Status => self.status_text(),
            Tab::Providers => self.providers_text(width),
            Tab::Usage => self.usage_text(width),
            Tab::Agents => self.agents_text(),
            Tab::Config => self.config_text(panel.section),
        }
    }

    fn freshness(&self) -> String {
        if self.status_refresh.is_some() {
            return "refreshing…".into();
        }
        self.status_refreshed_at
            .map(|at| format!("updated {} ago", format_elapsed(at.elapsed())))
            .unwrap_or_else(|| "not refreshed yet".into())
    }

    fn status_text(&self) -> Text<'static> {
        let session = self
            .provider_sessions
            .get(self.session_selection)
            .filter(|_| !self.provider_sessions.is_empty());
        let mut text = Text::from(vec![
            row("Version", env!("CARGO_PKG_VERSION").to_owned(), Color::Gray),
            row("Working dir", self.cwd.display().to_string(), Color::Gray),
            row(
                "Config",
                crate::Config::path()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|_| "unavailable".into()),
                Color::Gray,
            ),
            // Codex declines an untracked directory and Vibe drops AGENTS.md in
            // one it does not trust, so say so here rather than letting the user
            // meet it as a failed request.
            match (
                is_version_controlled(&self.cwd),
                self.orchestrator.directory_trust(&self.cwd),
            ) {
                (true, _) => row("Version control", "git".to_owned(), Color::Gray),
                (false, Some(Trust::Trusted)) => row(
                    "Version control",
                    "none · you trust this directory · agent edits cannot be undone".to_owned(),
                    Color::Yellow,
                ),
                (false, Some(Trust::Untrusted)) => row(
                    "Version control",
                    "none · not trusted · Codex will not run here · /trust".to_owned(),
                    Color::Yellow,
                ),
                (false, None) => row(
                    "Version control",
                    "none · Ducky will ask before Codex or Vibe runs · /trust".to_owned(),
                    Color::Yellow,
                ),
            },
            Line::raw(""),
            row("Selection", self.selection_label(), Color::Cyan),
            row(
                "Provider",
                self.footer_provider()
                    .map(|provider| provider_title(provider).to_owned())
                    .unwrap_or_else(|| "auto".into()),
                Color::Cyan,
            ),
            row("Model", self.footer_model(), Color::Cyan),
            row("Effort", self.effort_label(), Color::Gray),
            row(
                "Sub-agents",
                if self.subagents { "adaptive" } else { "off" }.to_owned(),
                Color::Gray,
            ),
            Line::raw(""),
            row(
                "Session tokens",
                format!(
                    "{} in · {} out",
                    compact_number(self.session_input_tokens),
                    compact_number(self.session_output_tokens)
                ),
                Color::Gray,
            ),
            row(
                "Provider chat",
                session
                    .map(|session| {
                        format!(
                            "{} · {} · {}",
                            session.title,
                            session.status,
                            provider_title(session.provider)
                        )
                    })
                    .unwrap_or_else(|| "none captured yet".into()),
                Color::Gray,
            ),
            row(
                "Session ID",
                session
                    .and_then(|session| session.native_id.clone())
                    .unwrap_or_else(|| "not exposed by the provider".into()),
                Color::DarkGray,
            ),
        ]);
        text.push_line("");
        text.push_line(row(
            "Live quota",
            format!(
                "{}/{} providers reporting · {}",
                self.providers_reporting_quota(),
                ProviderId::ALL.len(),
                self.freshness()
            ),
            Color::Gray,
        ));
        text
    }

    fn providers_reporting_quota(&self) -> usize {
        self.quota
            .values()
            .filter(|metadata| {
                metadata
                    .quota_windows
                    .iter()
                    .any(|window| window.used_percent.is_some())
            })
            .count()
    }

    fn providers_text(&self, width: u16) -> Text<'static> {
        let mut text = Text::default();
        for provider in ProviderId::ALL {
            for line in self.status_block(provider, width) {
                text.push_line(line);
            }
        }
        text.push_line(Line::styled(
            format!(
                "{}/{} providers report live quota · {} · r to refresh",
                self.providers_reporting_quota(),
                ProviderId::ALL.len(),
                self.freshness()
            ),
            Style::default().fg(Color::DarkGray),
        ));
        text
    }

    fn usage_text(&self, width: u16) -> Text<'static> {
        let mut text = Text::default();
        text.push_line(heading("This Ducky session"));
        text.push_line(row(
            "Tokens",
            format!(
                "{} input · {} output",
                compact_number(self.session_input_tokens),
                compact_number(self.session_output_tokens)
            ),
            Color::Gray,
        ));
        text.push_line(row(
            "Provider chats",
            self.provider_sessions.len().to_string(),
            Color::Gray,
        ));
        text.push_line("");

        text.push_line(heading("Observed locally"));
        text.push_line(Line::styled(
            "Requests Ducky itself made from this machine. This is not subscription quota.",
            Style::default().fg(Color::DarkGray),
        ));
        for provider in ProviderId::ALL {
            let value = self
                .observed_usage
                .get(&provider)
                .map(|summary| {
                    format!(
                        "{} req · {} tokens · ${:.4}",
                        summary.requests,
                        compact_number(
                            summary
                                .input_tokens
                                .saturating_add(summary.output_tokens)
                                .saturating_add(summary.cache_tokens)
                        ),
                        summary.cost_usd
                    )
                })
                .unwrap_or_else(|| "no local requests".into());
            text.push_line(row(provider_title(provider), value, Color::Gray));
        }
        text.push_line("");

        text.push_line(heading("Provider-reported limits"));
        for provider in ProviderId::ALL {
            let windows = self
                .quota
                .get(&provider)
                .map(|metadata| visible_windows(&metadata.quota_windows))
                .unwrap_or_default();
            if windows.is_empty() {
                continue;
            }
            text.push_line(Line::styled(
                provider_title(provider),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ));
            for window in windows {
                text.push_line(quota_line(window, width));
            }
            text.push_line("");
        }
        if self.providers_reporting_quota() == 0 {
            text.push_line(Line::styled(
                "No provider CLI reported a usable percentage. Press r to refresh.",
                Style::default().fg(Color::DarkGray),
            ));
        }
        text
    }

    fn config_text(&self, section: usize) -> Text<'static> {
        let config = self.orchestrator.config();
        let mut text = Text::default();
        match section {
            0 => {
                let routing = &config.routing;
                text.push_line(row(
                    "Adaptive team",
                    routing.adaptive_team.to_string(),
                    Color::Gray,
                ));
                text.push_line(row(
                    "Review risky tasks",
                    routing.review_risky_tasks.to_string(),
                    Color::Gray,
                ));
                text.push_line(row(
                    "Cooldown",
                    format!("{}s", routing.cooldown_seconds),
                    Color::Gray,
                ));
                // The session may have overridden the configured policy.
                let policy = self.orchestrator.provider_policy();
                text.push_line(row("Strategy", policy.strategy.to_string(), Color::Gray));
                text.push_line(row(
                    "Quota limit",
                    policy
                        .max_quota_used_percent
                        .map_or_else(|| "none".into(), |limit| format!("{limit:.0}% used")),
                    Color::Gray,
                ));
                text.push_line(row(
                    "Unknown quota",
                    policy.unknown_quota.to_string(),
                    Color::Gray,
                ));
                text.push_line(row(
                    "Prefer",
                    provider_list(&policy.prefer, "no preference"),
                    Color::Gray,
                ));
                text.push_line(row(
                    "Avoid",
                    provider_list(&policy.avoid, "none"),
                    Color::Gray,
                ));
            }
            1 => {
                let policy = &config.policy;
                text.push_line(row(
                    "Launch approval",
                    policy.require_launch_approval.to_string(),
                    Color::Gray,
                ));
                text.push_line(row(
                    "Integration approval",
                    policy.require_integration_approval.to_string(),
                    Color::Gray,
                ));
                text.push_line(row(
                    "Network tools",
                    policy.allow_network_tools.to_string(),
                    Color::Gray,
                ));
            }
            _ => {
                for (provider, settings) in &config.providers {
                    text.push_line(Line::from(vec![
                        Span::styled(
                            format!("{:<12}", provider_title(*provider)),
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            if settings.enabled {
                                "enabled"
                            } else {
                                "disabled"
                            },
                            Style::default().fg(if settings.enabled {
                                Color::Green
                            } else {
                                Color::DarkGray
                            }),
                        ),
                    ]));
                    text.push_line(row("  command", settings.command.clone(), Color::Gray));
                    if !settings.strengths.is_empty() {
                        text.push_line(row(
                            "  strengths",
                            settings.strengths.join(", "),
                            Color::DarkGray,
                        ));
                    }
                    if let Some(limit) = settings.daily_request_limit {
                        text.push_line(row(
                            "  daily limit",
                            format!("{limit} requests"),
                            Color::DarkGray,
                        ));
                    }
                    text.push_line("");
                }
            }
        }
        text.push_line("");
        text.push_line(Line::styled(
            "Read-only. Edit the config file to change these values.",
            Style::default().fg(Color::DarkGray),
        ));
        text
    }
    /// One compact provider block: a health line, one small bar per quota
    /// window, and locally observed usage.
    fn status_block(&self, provider: ProviderId, width: u16) -> Vec<Line<'static>> {
        let status = self.provider_statuses.get(&provider);
        let (dot, health) = match status {
            None => (Color::DarkGray, "not checked"),
            Some(status) if status.available() => (Color::Green, "available"),
            Some(status) if !status.installed => (Color::Red, "not installed"),
            Some(status) if !status.enabled => (Color::DarkGray, "disabled"),
            Some(_) => (Color::Yellow, "cooling down"),
        };
        let observed = self
            .observed_usage
            .get(&provider)
            .map(observed_usage_label)
            .unwrap_or_else(|| "no local requests".into());
        let mut lines = vec![Line::from(vec![
            Span::styled("● ", Style::default().fg(dot)),
            Span::styled(
                format!("{:<8}", provider_title(provider)),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("{health:<14}"), Style::default().fg(dot)),
            Span::styled(observed, Style::default().fg(Color::DarkGray)),
        ])];
        let windows = self
            .quota
            .get(&provider)
            .map(|metadata| visible_windows(&metadata.quota_windows))
            .unwrap_or_default();
        if windows.is_empty() {
            lines.push(Line::styled(
                "  no live quota reported by this CLI",
                Style::default().fg(Color::DarkGray),
            ));
        }
        for window in windows {
            lines.push(quota_line(window, width));
        }
        lines.push(Line::raw(""));
        lines
    }
    fn agents_text(&self) -> Text<'static> {
        let mut text = Text::from(vec![
            heading("Primary"),
            row(
                "Provider",
                self.active_provider
                    .map(|provider| provider_title(provider).to_owned())
                    .unwrap_or_else(|| "not selected".into()),
                Color::Cyan,
            ),
            row(
                "Model",
                self.active_model
                    .as_ref()
                    .map(|model| model.display_name.clone())
                    .unwrap_or_else(|| "not resolved".into()),
                Color::Gray,
            ),
            row("State", self.activity.clone(), Color::Gray),
            Line::raw(""),
            heading("Reviewer"),
            row(
                "Policy",
                if self.subagents {
                    "adaptive · risky tasks only"
                } else {
                    "off"
                }
                .to_owned(),
                Color::Magenta,
            ),
            row(
                "Model",
                self.reviewer_model
                    .as_ref()
                    .map(|model| model.display_name.clone())
                    .unwrap_or_else(|| "none used".into()),
                Color::Magenta,
            ),
        ]);
        let runs = self.latest_runs();
        if !runs.is_empty() {
            text.push_line("");
            text.push_line(heading("This turn"));
            for run in runs {
                for agent in run.agents() {
                    // The root of a run is the agent Ducky started; everything
                    // deeper is one the provider spawned for itself.
                    let name = if agent.path.is_root() {
                        format!("{} · {}", run.role.title(), provider_title(run.provider))
                    } else {
                        [agent.kind.clone(), Some(agent.label.clone())]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join(" · ")
                    };
                    let state = match agent.state {
                        State::Running => "running",
                        State::Done => "done",
                        State::Failed => "stopped",
                    };
                    let detail = [
                        agent
                            .model
                            .as_ref()
                            .map(|model| model.display_name.clone())
                            .unwrap_or_else(|| "model unreported".into()),
                        state.to_owned(),
                        format!("{} out", compact_number(agent.usage.output_tokens)),
                        format_elapsed(agent.elapsed()),
                    ]
                    .join(" · ");
                    text.push_line(Line::from(vec![
                        Span::styled(
                            format!("  {}{name}  ", "  ".repeat(agent.path.depth())),
                            Style::default().fg(if agent.path.is_root() {
                                match run.role {
                                    RunRole::Primary => Color::Cyan,
                                    RunRole::Reviewer => Color::Magenta,
                                }
                            } else {
                                Color::Blue
                            }),
                        ),
                        Span::styled(detail, Style::default().fg(Color::DarkGray)),
                    ]));
                }
            }
        }

        text.push_line("");
        text.push_line(Line::styled(
            "Ducky adds an independent Fast-tier reviewer only for risky tasks. Reviewer output is labeled separately and stays out of the conversation context. Agents nested below a run are ones the provider spawned for itself.",
            Style::default().fg(Color::DarkGray),
        ));
        text.push_line("");
        text.push_line(Line::styled(
            "/agents auto enables adaptive review · /agents off disables it",
            Style::default().fg(Color::DarkGray),
        ));
        text
    }

    /// The runs belonging to the most recent turn: the primary, the reviewer if
    /// one was used, and any agents they spawned.
    fn latest_runs(&self) -> Vec<&AgentRun> {
        let turn = self
            .entries
            .iter()
            .rposition(|entry| matches!(entry, Entry::User(_)))
            .map(|start| start + 1)
            .unwrap_or_default();
        self.entries[turn..]
            .iter()
            .filter_map(|entry| match entry {
                Entry::Run(run) => Some(run.as_ref()),
                _ => None,
            })
            .collect()
    }
}

async fn launch_native_session(
    spec: &NativeSessionSpec,
    cwd: &PathBuf,
) -> Result<NativeExitStatus> {
    let mut command = Command::new(&spec.command);
    command
        .args(&spec.args)
        .envs(spec.environment.iter().map(|(key, value)| (key, value)))
        .current_dir(cwd)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    command
        .status()
        .await
        .map(NativeExitStatus::from_process)
        .map_err(anyhow::Error::from)
}

/// One provider run: who answered, what they said, and what they delegated.
fn draw_run(run: &AgentRun, details: bool, spinner: &str, out: &mut Text<'static>) {
    let color = match run.role {
        RunRole::Primary => Color::Cyan,
        RunRole::Reviewer => Color::Magenta,
    };
    let model = run
        .root
        .model
        .as_ref()
        .map(|model| model.display_name.clone());
    // A restored turn carries no model: the provider's store does not record
    // which one wrote it, so the label says nothing rather than guessing.
    let label = [
        Some(run.role.title().to_owned()),
        Some(run.provider.to_string()),
        model,
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let mut header = vec![Span::styled(
        label,
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    )];
    if run.state == State::Running {
        header.push(Span::styled(
            format!("  {spinner} thinking"),
            Style::default().fg(Color::DarkGray),
        ));
    }
    out.push_line(Line::from(header));

    draw_nodes(&run.root, 0, details, spinner, out);

    if run.state != State::Running {
        let usage = run.usage();
        let elapsed = run.root.elapsed();
        // A run restored from a provider's history was not timed here and
        // cost nothing here. Reporting "answered in 0ms" would be a lie.
        if elapsed.is_zero() && usage.output_tokens == 0 {
            return;
        }
        let mut footer = format!("  ↳ answered in {}", format_elapsed(elapsed));
        if usage.output_tokens > 0 {
            footer.push_str(&format!(
                " · {} in · {} out",
                compact_number(usage.input_tokens + usage.cache_tokens),
                compact_number(usage.output_tokens)
            ));
        }
        if run.state == State::Failed {
            footer.push_str(" · stopped");
        }
        out.push_line(Line::styled(footer, Style::default().fg(Color::DarkGray)));
    }
}

/// What an agent did, in order. Sub-agents nest; everything else is a line.
fn draw_nodes(agent: &Agent, depth: usize, details: bool, spinner: &str, out: &mut Text<'static>) {
    let pad = "  ".repeat(depth + 1);
    for node in &agent.nodes {
        match node {
            Node::Text(text) => {
                for line in text.lines() {
                    out.push_line(Line::raw(format!("{pad}{line}")));
                }
            }
            // Thinking is noise until you ask for it.
            Node::Reasoning(text) if details => {
                for line in text.lines() {
                    out.push_line(Line::styled(
                        format!("{pad}{line}"),
                        Style::default()
                            .fg(Color::DarkGray)
                            .add_modifier(Modifier::ITALIC),
                    ));
                }
            }
            Node::Reasoning(_) => {}
            Node::Tool(tool) => {
                let (glyph, color) = match tool.outcome {
                    None => (spinner, Color::Yellow),
                    Some(ToolOutcome::Ok) => ("✓", Color::Green),
                    Some(ToolOutcome::Failed) => ("✗", Color::Red),
                };
                out.push_line(Line::from(vec![
                    Span::styled(format!("{pad}{glyph} "), Style::default().fg(color)),
                    Span::styled(tool.name.clone(), Style::default().fg(Color::Blue)),
                    Span::styled(
                        format!("  {}", compact_title(&tool.summary, 60)),
                        Style::default().fg(Color::DarkGray),
                    ),
                ]));
            }
            Node::Agent(child) => draw_agent(child, depth, details, spinner, out),
        }
    }
}

/// A sub-agent, drawn inside the caller's narrative where it was spawned.
///
/// It keeps Ducky's existing card gutter, so a delegated task reads as part
/// of the conversation rather than as a foreign panel. While it works, it is
/// open and streaming; once it reports back it folds down to one line, since
/// what matters then is the caller's answer.
fn draw_agent(agent: &Agent, depth: usize, details: bool, spinner: &str, out: &mut Text<'static>) {
    let pad = "  ".repeat(depth + 1);
    let title = [
        agent.kind.clone(),
        Some(agent.label.clone()),
        agent.model.as_ref().map(|model| model.display_name.clone()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");

    let mut summary = Vec::new();
    let tools = agent
        .nodes
        .iter()
        .filter(|node| matches!(node, Node::Tool(_)))
        .count();
    if tools > 0 {
        summary.push(format!("{tools} tool{}", if tools == 1 { "" } else { "s" }));
    }
    if agent.usage.output_tokens > 0 {
        summary.push(format!("{} out", compact_number(agent.usage.output_tokens)));
    }
    summary.push(format_elapsed(agent.elapsed()));
    let summary = summary.join(" · ");

    if agent.collapsed {
        out.push_line(Line::from(vec![
            Span::styled(
                format!("{pad}▸ {title}"),
                Style::default()
                    .fg(Color::Blue)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {summary}"), Style::default().fg(Color::DarkGray)),
        ]));
        return;
    }

    let state = match agent.state {
        State::Running => format!("{spinner} running"),
        State::Done => "done".into(),
        State::Failed => "stopped".into(),
    };
    out.push_line(Line::from(vec![
        Span::styled(
            format!("{pad}┌─ {title} "),
            Style::default()
                .fg(Color::Blue)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("· {state} ─"), Style::default().fg(Color::DarkGray)),
    ]));

    // The gutter has to sit under the card's own corner, so the agent's insides
    // are laid out relative to the card and the gutter supplies the indent.
    let mut body = Text::default();
    draw_nodes(agent, 0, details, spinner, &mut body);
    for line in body.lines {
        let mut spans = vec![Span::styled(
            format!("{pad}│"),
            Style::default().fg(Color::Blue),
        )];
        spans.extend(line.spans);
        out.push_line(Line::from(spans));
    }

    out.push_line(Line::styled(
        format!("{pad}└─ {summary}"),
        Style::default().fg(Color::DarkGray),
    ));
}

fn format_elapsed(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 60 {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

fn provider_title(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::Claude => "Claude",
        ProviderId::Codex => "Codex",
        ProviderId::Gemini => "Gemini",
        ProviderId::Mistral => "Vibe",
    }
}

fn compact_title(value: &str, maximum: usize) -> String {
    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.chars().count() <= maximum {
        return value;
    }
    value
        .chars()
        .take(maximum.saturating_sub(1))
        .chain(std::iter::once('…'))
        .collect()
}

/// One chat in the resume picker: when it last changed, whose chat it is, what
/// it was about, and — when the list spans directories — where it happened.
fn chat_row(chat: &ChatSummary, width: u16, directory_only: bool) -> Line<'static> {
    let age = relative_time(chat.updated_at, Utc::now());
    let mut spans = vec![
        Span::styled(format!("{age:>7}  "), Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!("{:<7}", provider_title(chat.provider)),
            Style::default().fg(provider_color(chat.provider)),
        ),
    ];
    // Reserve the columns already spent so a narrow terminal clips the title
    // instead of wrapping the row.
    let spent = 7 + 2 + 7 + 2;
    let directory = match (directory_only, chat.working_directory.as_ref()) {
        (false, Some(directory)) => Some(compact_title(&directory.to_string_lossy(), 24)),
        _ => None,
    };
    let title_width = usize::from(width)
        .saturating_sub(
            spent
                + directory
                    .as_ref()
                    .map_or(0, |value| value.chars().count() + 2),
        )
        .max(16);
    spans.push(Span::raw(compact_title(&chat.title, title_width)));
    if let Some(directory) = directory {
        spans.push(Span::styled(
            format!("  {directory}"),
            Style::default().fg(Color::DarkGray),
        ));
    }
    Line::from(spans)
}

fn provider_color(provider: ProviderId) -> Color {
    match provider {
        ProviderId::Claude => Color::Magenta,
        ProviderId::Codex => Color::Green,
        ProviderId::Gemini => Color::Blue,
        ProviderId::Mistral => Color::Yellow,
    }
}

/// A compact age such as `3m`, `2h`, or `5d`. A chat with a clock-skewed future
/// timestamp reads as `now` rather than a negative age.
fn relative_time(moment: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = now.signed_duration_since(moment).num_seconds();
    match seconds {
        ..60 => "now".into(),
        60..3_600 => format!("{}m", seconds / 60),
        3_600..86_400 => format!("{}h", seconds / 3_600),
        86_400..2_592_000 => format!("{}d", seconds / 86_400),
        _ => format!("{}mo", seconds / 2_592_000),
    }
}

/// The visual height a wrapped paragraph will occupy, measured with the same
/// word wrapping it renders with. Dividing each line's width by the available
/// columns undercounts, because a word too long for the remaining columns moves
/// to the next row rather than being split there; an undercounted maximum leaves
/// the end of a long transcript unreachable by scrolling.
fn wrapped_height(paragraph: &Paragraph<'_>, width: u16) -> u16 {
    u16::try_from(paragraph.line_count(width.max(1))).unwrap_or(u16::MAX)
}

fn char_byte(value: &str, index: usize) -> usize {
    value
        .char_indices()
        .nth(index)
        .map(|(i, _)| i)
        .unwrap_or(value.len())
}
fn quota_color(percent: f64) -> Color {
    if percent >= 85.0 {
        Color::Red
    } else if percent >= 60.0 {
        Color::Yellow
    } else {
        Color::Green
    }
}
/// Transcript rows kept visible before the completion popup may claim space.
const MINIMUM_TRANSCRIPT_HEIGHT: u16 = 3;
/// Wrapped input rows the composer grows to before it scrolls internally.
const COMPOSER_MAXIMUM_ROWS: usize = 5;
const MINIMUM_PANEL_WIDTH: u16 = 24;
const MINIMUM_PANEL_HEIGHT: u16 = 8;

/// The panel tracks the terminal instead of assuming a size: it keeps a side
/// margin, leaves room above for the tail of the transcript when the terminal is
/// tall enough, and takes the whole area on a small one rather than clipping.
fn panel_area(area: Rect) -> Rect {
    let horizontal = if area.width >= 60 { 2 } else { 0 };
    let top = if area.height >= 24 {
        (area.height / 6).min(6)
    } else {
        0
    };
    Rect {
        x: area.x + horizontal,
        y: area.y + top,
        width: area.width.saturating_sub(horizontal * 2),
        height: area.height.saturating_sub(top),
    }
}

/// Columns available for text inside the bordered, padded composer.
fn composer_columns(width: u16) -> u16 {
    width.saturating_sub(4).max(1)
}

/// Height of the bordered composer: two border rows plus the wrapped input, so a
/// long prompt grows the box instead of scrolling it sideways. It stops growing
/// before it can crowd out the transcript.
fn composer_height(characters: usize, width: u16) -> u16 {
    let columns = usize::from(composer_columns(width));
    let rows = (characters + 1).div_ceil(columns);
    rows.clamp(1, COMPOSER_MAXIMUM_ROWS) as u16 + 2
}

/// Hard character wrap. Word wrapping would put the caret in a different place
/// than the text it belongs to.
fn wrap_columns(value: &str, columns: u16) -> Vec<String> {
    let columns = usize::from(columns.max(1));
    let mut rows = value
        .chars()
        .collect::<Vec<_>>()
        .chunks(columns)
        .map(|chunk| chunk.iter().collect::<String>())
        .collect::<Vec<_>>();
    // A cursor sitting past a full final row needs a row of its own.
    if rows.is_empty() || value.chars().count().is_multiple_of(columns) {
        rows.push(String::new());
    }
    rows
}

/// One row of selectable titles; the active one is reversed out of the surface,
/// as in a tab strip.
fn tab_row<'a>(titles: impl Iterator<Item = &'a str>, selected: usize) -> Line<'static> {
    let mut spans = Vec::new();
    for (index, title) in titles.enumerate() {
        let style = if index == selected {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray)
        };
        spans.push(Span::styled(format!(" {title} "), style));
        spans.push(Span::raw(" "));
    }
    Line::from(spans)
}

/// The key hints shorten with the terminal rather than being cut off mid-word.
fn panel_hint(sections: bool, width: u16) -> &'static str {
    let width = usize::from(width);
    let candidates: [&'static str; 3] = if sections {
        [
            "←/→/tab to switch · s for section · ↑↓ to scroll · esc to close",
            "←/→ tabs · s section · ↑↓ scroll · esc",
            "←/→ · s · esc",
        ]
    } else {
        [
            "←/→/tab to switch · ↑↓ to scroll · r to refresh · esc to close",
            "←/→ tabs · ↑↓ scroll · r refresh · esc",
            "←/→ · r · esc",
        ]
    };
    candidates
        .into_iter()
        .find(|hint| hint.chars().count() <= width)
        .unwrap_or("")
}

fn heading(title: &str) -> Line<'static> {
    Line::styled(
        title.to_owned(),
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )
}

/// A dialog button. The focused one is filled, so which key Enter presses is
/// legible at a glance and on a monochrome terminal.
fn button(label: &str, focused: bool, color: Color) -> Span<'static> {
    let style = if focused {
        Style::default()
            .fg(Color::Black)
            .bg(color)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    Span::styled(label.to_owned(), style)
}

/// Label column, wide enough for the longest field on any tab so values line up
/// across them.
const LABEL_WIDTH: usize = 22;

/// `Label                 value`. A label at or past the column keeps a space of
/// its own instead of running into the value.
fn row(label: &str, value: String, color: Color) -> Line<'static> {
    let mut label = format!("{label:<LABEL_WIDTH$}");
    if !label.ends_with(' ') {
        label.push(' ');
    }
    Line::from(vec![
        Span::styled(label, Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(value, Style::default().fg(color)),
    ])
}

/// Windows worth a row: measured ones first, capped so a provider that reports
/// many buckets (Gemini) cannot push the others off screen.
fn visible_windows(windows: &[QuotaWindow]) -> Vec<&QuotaWindow> {
    const MAXIMUM: usize = 4;
    let (measured, unmeasured): (Vec<_>, Vec<_>) = windows
        .iter()
        .partition(|window| window.used_percent.is_some());
    measured
        .into_iter()
        .chain(unmeasured)
        .take(MAXIMUM)
        .collect()
}

const BAR_WIDTH: u16 = 12;

/// `  weekly Opus    ████░░░░░░░░  34%  resets in 2d 4h`
fn quota_line(window: &QuotaWindow, width: u16) -> Line<'static> {
    let color = window
        .used_percent
        .map(quota_color)
        .unwrap_or(Color::DarkGray);
    let mut spans = vec![
        Span::raw("  "),
        Span::styled(
            format!("{:<16}", compact_title(&window.label, 16)),
            Style::default().fg(Color::Gray),
        ),
    ];
    spans.extend(quota_bar(window.used_percent, BAR_WIDTH, color));
    let percent = window
        .used_percent
        .map(|percent| format!("{percent:.0}%"))
        .unwrap_or_else(|| "—".into());
    spans.push(Span::styled(
        format!(" {percent:>4} used"),
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    ));
    let detail = quota_detail(window);
    // Only spend the remaining columns on the reset/window detail when they fit.
    if !detail.is_empty() && width >= 44 + detail.chars().count() as u16 {
        spans.push(Span::styled(
            format!("  {detail}"),
            Style::default().fg(Color::DarkGray),
        ));
    }
    Line::from(spans)
}

fn quota_bar(percent: Option<f64>, width: u16, color: Color) -> Vec<Span<'static>> {
    let width = usize::from(width);
    let Some(percent) = percent else {
        return vec![Span::styled(
            "░".repeat(width),
            Style::default().fg(Color::DarkGray),
        )];
    };
    // Any measured usage keeps at least one cell, so a small percentage never
    // renders as the empty bar that means "unknown".
    let scaled = ((percent / 100.0) * width as f64).round() as usize;
    let filled = if percent > 0.0 {
        scaled.clamp(1, width)
    } else {
        0
    };
    vec![
        Span::styled("█".repeat(filled), Style::default().fg(color)),
        Span::styled(
            "░".repeat(width - filled),
            Style::default().fg(Color::DarkGray),
        ),
    ]
}

/// Reset time relative to now; provider-specific window length as a fallback.
fn quota_detail(window: &QuotaWindow) -> String {
    if let Some(resets_at) = window.resets_at {
        let remaining = resets_at - chrono::Utc::now().timestamp();
        return if remaining <= 0 {
            "resets now".into()
        } else {
            format!("resets in {}", format_countdown(remaining))
        };
    }
    window
        .window_minutes
        .map(|minutes| format!("{} window", format_countdown(minutes as i64 * 60)))
        .unwrap_or_default()
}

fn format_countdown(seconds: i64) -> String {
    let minutes = seconds / 60;
    let (days, hours, minutes) = (minutes / 1440, (minutes % 1440) / 60, minutes % 60);
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else {
        format!("{}m", minutes.max(1))
    }
}

fn observed_usage_label(summary: &UsageSummary) -> String {
    let tokens = summary
        .input_tokens
        .saturating_add(summary.output_tokens)
        .saturating_add(summary.cache_tokens);
    format!(
        "local: {} req · {} tokens",
        summary.requests,
        compact_number(tokens)
    )
}

fn compact_number(value: u64) -> String {
    if value >= 1_000_000 {
        format!("{:.1}m", value as f64 / 1_000_000.0)
    } else if value >= 1_000 {
        format!("{:.1}k", value as f64 / 1_000.0)
    } else {
        value.to_string()
    }
}

fn parse_percent(value: &str) -> Result<Option<f64>, String> {
    if matches!(value.trim().to_ascii_lowercase().as_str(), "none" | "off") {
        return Ok(None);
    }
    match value.trim_end_matches('%').parse::<f64>() {
        Ok(limit) if (0.0..=100.0).contains(&limit) => Ok(Some(limit)),
        _ => Err(format!(
            "{value:?} is not a quota limit between 0 and 100, or none"
        )),
    }
}

fn parse_providers(values: &[&str]) -> Result<Vec<ProviderId>, String> {
    values
        .iter()
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .parse::<ProviderId>()
                .map_err(|error| error.to_string())
        })
        .collect()
}

fn provider_list(providers: &[ProviderId], empty: &str) -> String {
    if providers.is_empty() {
        return empty.to_owned();
    }
    providers
        .iter()
        .map(ProviderId::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

pub async fn run(orchestrator: &Orchestrator, cwd: PathBuf) -> Result<()> {
    let mut terminal = ratatui::init();
    let result = App::new(orchestrator, cwd).run(&mut terminal).await;
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_cursor_is_safe() {
        assert_eq!(char_byte("a🦆b", 2), 5)
    }
    #[test]
    fn command_registry_contains_required_pages() {
        for name in [
            "/status", "/usage", "/config", "/use", "/model", "/tier", "/agents", "/session",
        ] {
            assert!(COMMANDS.iter().any(|(value, _)| *value == name));
        }
    }

    /// The old `/provider` lock sat one letter from the `/providers` panel, and
    /// `/agent` one letter from `/agents`, so a plural typo silently dropped the
    /// argument and left routing on auto. No command may share a prefix with
    /// another that takes a different argument.
    #[test]
    fn no_command_is_a_prefix_of_another() {
        for (name, _) in COMMANDS {
            for (other, _) in COMMANDS {
                assert!(
                    name == other || !other.starts_with(name),
                    "{other} shadows {name} in prefix completion"
                );
            }
        }
    }

    #[test]
    fn panel_tabs_cycle_in_both_directions() {
        let mut panel = Panel::new(Tab::Status);
        panel.cycle_tab(-1);
        assert_eq!(panel.tab, Tab::Config);
        panel.cycle_tab(1);
        assert_eq!(panel.tab, Tab::Status);
    }

    #[test]
    fn switching_tabs_resets_scroll_and_section() {
        let mut panel = Panel::new(Tab::Config);
        panel.cycle_section(1);
        panel.maximum_scroll.set(20);
        panel.scroll_by(5);
        assert_eq!(panel.section, 1);
        assert_eq!(panel.scroll.get(), 5);
        panel.select(Tab::Usage);
        assert_eq!(panel.section, 0);
        assert_eq!(panel.scroll.get(), 0);
    }

    #[test]
    fn sections_cycle_only_on_tabs_that_have_them() {
        let mut usage = Panel::new(Tab::Usage);
        usage.cycle_section(1);
        assert_eq!(usage.section, 0);

        let mut config = Panel::new(Tab::Config);
        config.cycle_section(-1);
        assert_eq!(config.section, Tab::Config.sections().len() - 1);
    }

    #[test]
    fn panel_scroll_stays_within_the_measured_content() {
        let panel = Panel::new(Tab::Providers);
        panel.maximum_scroll.set(7);
        panel.scroll_by(100);
        assert_eq!(panel.scroll.get(), 7);
        panel.scroll_by(-100);
        assert_eq!(panel.scroll.get(), 0);
        panel.scroll_to_end();
        assert_eq!(panel.scroll.get(), 7);
    }

    #[test]
    fn panel_fits_inside_the_terminal_at_every_size() {
        for width in [20_u16, 40, 80, 200] {
            for height in [6_u16, 10, 24, 60] {
                let area = Rect::new(0, 0, width, height);
                let panel = panel_area(area);
                assert!(panel.right() <= area.right(), "{width}x{height}");
                assert!(panel.bottom() <= area.bottom(), "{width}x{height}");
            }
        }
    }

    #[test]
    fn panel_lets_the_transcript_peek_above_on_a_tall_terminal() {
        let tall = panel_area(Rect::new(0, 0, 100, 40));
        assert!(tall.y > 0);
        // A short terminal spends every row on the panel instead.
        assert_eq!(panel_area(Rect::new(0, 0, 80, 12)).y, 0);
    }

    #[test]
    fn composer_grows_with_wrapped_input_and_then_stops() {
        assert_eq!(composer_height(0, 40), 3);
        assert_eq!(composer_height(40, 40), 4);
        assert_eq!(
            composer_height(4_000, 40),
            COMPOSER_MAXIMUM_ROWS as u16 + 2,
            "the composer must stop growing instead of pushing out the transcript"
        );
        // A narrow terminal must still leave the composer a usable row.
        assert_eq!(composer_height(0, 1), 3);
    }

    #[test]
    fn panel_hints_shorten_instead_of_being_clipped() {
        for width in [0_u16, 13, 38, 62, 200] {
            for sections in [false, true] {
                let hint = panel_hint(sections, width);
                assert!(
                    hint.chars().count() <= usize::from(width),
                    "{hint:?} overflows {width} columns"
                );
            }
        }
        assert!(panel_hint(false, 200).contains("r to refresh"));
        assert!(panel_hint(true, 40).contains('s'));
    }

    #[test]
    fn a_restorable_chat_shows_its_age_and_survives_a_narrow_terminal() {
        let now = chrono::Utc::now();
        assert_eq!(relative_time(now, now), "now");
        assert_eq!(relative_time(now - chrono::Duration::minutes(5), now), "5m");
        assert_eq!(relative_time(now - chrono::Duration::hours(9), now), "9h");
        assert_eq!(relative_time(now - chrono::Duration::days(3), now), "3d");
        assert_eq!(
            relative_time(now + chrono::Duration::hours(1), now),
            "now",
            "a clock-skewed timestamp never reads as a negative age"
        );

        let chat = ChatSummary {
            provider: ProviderId::Claude,
            native_id: "abc".into(),
            title: "Implement the resume feature across every provider".into(),
            working_directory: Some(PathBuf::from("/work/app")),
            updated_at: now - chrono::Duration::hours(2),
            source: PathBuf::from("/tmp/abc.jsonl"),
        };

        let narrow = chat_row(&chat, 30, false).to_string();
        assert!(narrow.contains("2h"), "{narrow}");
        assert!(narrow.contains("Claude"), "{narrow}");
        assert!(narrow.contains('…'), "the title is clipped, not wrapped");
        assert!(
            !chat_row(&chat, 100, true).to_string().contains("/work/app"),
            "a directory-scoped listing does not repeat the directory on every row"
        );
        assert!(
            chat_row(&chat, 100, false)
                .to_string()
                .contains("/work/app"),
            "a listing spanning directories says where each chat happened"
        );
    }

    #[test]
    fn a_long_label_never_runs_into_its_value() {
        let line = row("Integration approval", "true".into(), Color::Gray).to_string();
        assert!(line.starts_with("Integration approval "));
        assert!(line.ends_with(" true"));
        assert!(
            row("Cooldown", "300s".into(), Color::Gray)
                .to_string()
                .starts_with("Cooldown  ")
        );
    }

    #[test]
    fn composer_wrap_keeps_a_row_for_a_cursor_past_the_last_column() {
        assert_eq!(wrap_columns("", 4), vec![""]);
        assert_eq!(wrap_columns("abcd", 4), vec!["abcd", ""]);
        assert_eq!(wrap_columns("abcde", 4), vec!["abcd", "e"]);
        assert_eq!(wrap_columns("a🦆b", 2), vec!["a🦆", "b"]);
    }
    /// Each run in flight is folded into its own place in the transcript, so the
    /// reviewer's narration can never be appended to the primary's answer.
    #[test]
    fn each_role_streams_into_its_own_entry() {
        let mut run = ActiveRun::new();
        run.track(RunRole::Primary, 4);
        run.track(RunRole::Reviewer, 5);
        assert_eq!(run.entry(RunRole::Primary), Some(4));
        assert_eq!(run.entry(RunRole::Reviewer), Some(5));
    }

    fn rendered(run: &AgentRun, details: bool) -> String {
        let mut text = Text::default();
        draw_run(run, details, "⠋", &mut text);
        text.lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn claude_run() -> AgentRun {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Claude, None);
        for event in crate::transcode::transcode_all(
            ProviderId::Claude,
            include_str!("../tests/fixtures/streams/claude_subagent.jsonl"),
        ) {
            run.apply(event);
        }
        run
    }

    /// The point of all of this: a sub-agent is drawn as its own thing, inside
    /// the primary's answer, and its tool calls are visible as its own.
    #[test]
    fn a_subagent_is_drawn_nested_under_the_primary_that_spawned_it() {
        let mut run = claude_run();
        // Expand it: a finished sub-agent collapses, and its insides are what is
        // under test here.
        if let Some(Node::Agent(agent)) = run
            .root
            .nodes
            .iter_mut()
            .find(|node| matches!(node, Node::Agent(_)))
        {
            agent.collapsed = false;
        }
        let text = rendered(&run, false);

        assert!(text.contains("primary · claude"), "{text}");
        let card = text
            .lines()
            .find(|line| line.contains("┌─ Explore · Find functions in src/"))
            .expect("the sub-agent gets its own card");

        // The gutter has to hang under the card's corner, or the sub-agent's
        // work reads as if the primary had done it.
        let indent = card.len() - card.trim_start().len();
        let inside = text
            .lines()
            .filter(|line| line.contains("✓"))
            .collect::<Vec<_>>();
        assert_eq!(inside.len(), 3, "its three tool calls: {text}");
        assert!(
            inside
                .iter()
                .all(|line| line.starts_with(&format!("{}│", " ".repeat(indent)))),
            "each is drawn inside the gutter, aligned under the card: {text}"
        );
        assert!(
            text.contains("The Explore agent found three functions"),
            "the primary's own answer is still its own: {text}"
        );
    }

    /// A finished sub-agent folds to one line, so a run with several of them
    /// stays readable.
    #[test]
    fn a_finished_subagent_renders_as_a_single_summary_line() {
        let text = rendered(&claude_run(), false);
        let summary = text
            .lines()
            .find(|line| line.contains("▸ Explore"))
            .expect("the collapsed sub-agent: {text}");
        assert!(summary.contains("3 tools"), "{summary}");
        assert!(!text.contains("┌─ Explore"), "it is not also expanded");
    }

    /// Thinking is hidden until asked for. It used to be dumped into the answer.
    #[test]
    fn reasoning_appears_only_under_details() {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Mistral, None);
        for event in crate::transcode::transcode_all(
            ProviderId::Mistral,
            include_str!("../tests/fixtures/streams/vibe_tool.jsonl"),
        ) {
            run.apply(event);
        }
        assert!(!rendered(&run, false).contains("The user wants me to list"));
        assert!(rendered(&run, true).contains("The user wants me to list"));
    }

    /// A run read back from a provider's history was not timed or paid for here.
    #[test]
    fn a_restored_turn_claims_neither_a_duration_nor_a_model() {
        let run = AgentRun::restored(ProviderId::Claude, "an older answer".into());
        let text = rendered(&run, false);
        assert!(text.contains("an older answer"));
        assert!(!text.contains("answered in"), "{text}");
        assert_eq!(text.lines().next(), Some("primary · claude"), "{text}");
    }
    #[test]
    fn elapsed_time_is_human_readable() {
        assert_eq!(format_elapsed(Duration::from_secs(9)), "9s");
        assert_eq!(format_elapsed(Duration::from_secs(65)), "1m 05s");
    }
    #[test]
    fn session_titles_are_compact_and_single_line() {
        assert_eq!(compact_title("fix\n  the parser", 20), "fix the parser");
        assert_eq!(
            compact_title("a very long provider session title", 12),
            "a very long…"
        );
    }
    #[test]
    fn follow_scroll_tracks_bottom_and_manual_scroll_returns_to_follow() {
        assert_eq!(ScrollState::Follow.offset(40), 40);
        let manual = ScrollState::Follow.up(12);
        assert_eq!(manual.offset(40), 28);
        assert_eq!(manual.down(12), ScrollState::Follow);
    }

    #[test]
    fn wrapped_height_fits_render_areas() {
        let text = Text::from(vec![Line::raw("123456789"), Line::raw("")]);
        let paragraph = Paragraph::new(text).wrap(Wrap { trim: false });
        assert_eq!(wrapped_height(&paragraph, 4), 4);
    }

    #[test]
    fn wrapped_height_counts_the_rows_word_wrapping_actually_uses() {
        // Four words of three columns each fit two per row, so the line occupies
        // two rows even though its 15 columns divide into a single row of 16.
        let paragraph =
            Paragraph::new(Text::from(Line::raw("aaa bbb ccc ddd"))).wrap(Wrap { trim: false });

        assert_eq!(wrapped_height(&paragraph, 8), 2);
        assert_eq!(
            wrapped_height(&paragraph, 16),
            1,
            "a line that fits stays on one row"
        );
    }

    fn window(label: &str, used_percent: Option<f64>) -> QuotaWindow {
        QuotaWindow {
            label: label.into(),
            used_percent,
            window_minutes: None,
            resets_at: None,
            source: crate::quota::QuotaSource::ProviderReported,
        }
    }

    #[test]
    fn quota_bar_fills_proportionally_and_stays_small() {
        let spans = quota_bar(Some(50.0), BAR_WIDTH, Color::Green);
        let rendered = spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert_eq!(rendered, "██████░░░░░░");
        assert_eq!(rendered.chars().count(), usize::from(BAR_WIDTH));
    }

    #[test]
    fn unknown_percentage_renders_an_empty_bar_not_zero_percent() {
        let line = quota_line(&window("current week", None), 80);
        let rendered = line.to_string();
        assert!(rendered.contains('░') && !rendered.contains('█'));
        assert!(rendered.contains("— used"));
        assert!(!rendered.contains("0%"));
    }

    #[test]
    fn measured_windows_are_shown_first_and_capped() {
        let windows = vec![
            window("a", None),
            window("b", Some(10.0)),
            window("c", Some(20.0)),
            window("d", Some(30.0)),
            window("e", Some(40.0)),
            window("f", Some(50.0)),
        ];
        let visible = visible_windows(&windows);
        assert_eq!(visible.len(), 4);
        assert_eq!(
            visible.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(),
            ["b", "c", "d", "e"]
        );
    }

    #[test]
    fn narrow_terminals_drop_the_reset_detail_instead_of_overflowing() {
        let mut window = window("current session", Some(48.0));
        window.resets_at = Some(chrono::Utc::now().timestamp() + 3 * 3600);
        assert!(quota_line(&window, 80).to_string().contains("resets in 3h"));
        let narrow = quota_line(&window, 40);
        assert!(!narrow.to_string().contains("resets"));
        assert!(narrow.width() <= 40);
    }

    #[test]
    fn countdown_is_compact() {
        assert_eq!(format_countdown(30), "1m");
        assert_eq!(format_countdown(3 * 3600 + 300), "3h 05m");
        assert_eq!(format_countdown(50 * 3600), "2d 2h");
    }

    #[test]
    fn status_usage_label_combines_persisted_tokens() {
        let summary = UsageSummary {
            provider: ProviderId::Claude,
            requests: 3,
            input_tokens: 600,
            output_tokens: 400,
            cache_tokens: 2_000,
            cost_usd: 0.0,
            last_used: chrono::Utc::now(),
            reset_at: None,
            limit_status: None,
        };
        assert_eq!(observed_usage_label(&summary), "local: 3 req · 3.0k tokens");
    }
}
