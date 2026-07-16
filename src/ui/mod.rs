//! The full-screen terminal interface.

pub mod picker;

pub mod chat;
pub mod command;
pub mod composer;
pub mod format;
pub mod gauge;
pub mod interaction;
mod markdown;
pub mod pages;
pub mod panel;
mod restore;
pub mod session;
pub mod stats;
pub mod transcript;
pub mod trust;

use chat::*;
use command::*;
use composer::*;
use format::*;
use gauge::*;
use interaction::*;
use panel::*;
use stats::*;
use transcript::*;
use trust::*;

use crate::{
    Orchestrator, ProviderId,
    agent::tree::{Agent, AgentRun, Node, RunRole, State},
    agent::{
        event::{RunEvent, ToolOutcome},
        interaction::InteractionResponse,
    },
    history::{ChatSummary, HistoryIndex, HistoryScope},
    orchestrator::{ChatProgress, ChatRequest, ChatResult},
    provider::approval::ApprovalMode,
    provider::catalog::{ModelCatalog, ModelTier, SelectionMode},
    provider::handoff::{DETACH_KEY, PreparedNativeSession, SessionOutcome},
    provider::metadata::{ModelIdentity, extract_model_metadata, extract_session_id},
    routing::ReviewMode,
    routing::policy::{ProviderPolicy, RoutingStrategy, UnknownQuota},
    session::{Conversation, Turn},
    store::{ConversationSummary, DuckyStatistics},
    trust::Trust,
    trust::preflight::{self, TrustRequest, is_version_controlled},
    ui::picker::{PickerAction, Restorable, ResumePicker},
    usage::activity::Activity,
    usage::quota::{ProviderMetadata, QuotaWindow, extract as extract_quota},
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
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{sync::mpsc, task::JoinHandle, time::MissedTickBehavior};

impl Tab {
    const ALL: [Tab; 6] = [
        Tab::Status,
        Tab::Stats,
        Tab::Providers,
        Tab::Usage,
        Tab::Agents,
        Tab::Config,
    ];

    fn title(self) -> &'static str {
        match self {
            Tab::Status => "Status",
            Tab::Stats => "Stats",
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
            Tab::Stats => &["Overview", "Models"],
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

impl Panel {
    fn new(tab: Tab) -> Self {
        Self {
            tab,
            section: 0,
            scroll: Cell::new(0),
            maximum_scroll: Cell::new(0),
            range: StatsRange::default(),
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

struct App<'a> {
    orchestrator: &'a Orchestrator,
    catalog: ModelCatalog,
    cwd: PathBuf,
    trust_dialog: Option<TrustDialog>,
    interaction_dialog: Option<InteractionDialog>,
    interaction_responses: Option<mpsc::UnboundedSender<InteractionResponse>>,
    /// The conversation being had: every turn, the settings it is being had
    /// under, and the provider sessions behind it. This is the state a resume
    /// restores, and the only thing here that is written to disk.
    conversation: Conversation,
    /// What the screen shows. Derived from `conversation`, plus the status cards
    /// and the run currently streaming, neither of which is conversation.
    entries: Vec<Entry>,
    input: String,
    cursor: usize,
    active_provider: Option<ProviderId>,
    active_model: Option<ModelIdentity>,
    reviewer_model: Option<ModelIdentity>,
    details: bool,
    activity: String,
    status: String,
    scroll: ScrollState,
    quit: bool,
    completion: usize,
    panel: Option<Panel>,
    provider_statuses: BTreeMap<ProviderId, crate::ProviderStatus>,
    quota: BTreeMap<ProviderId, ProviderMetadata>,
    observed_usage: BTreeMap<ProviderId, UsageSummary>,
    statistics: DuckyStatistics,
    /// Tokens per day per model, for the Stats graph and chart. Reloaded with
    /// the usage summaries, from the same events.
    usage_activity: Activity,
    status_refreshed_at: Option<Instant>,
    status_refresh: Option<JoinHandle<StatusRefresh>>,
    gemini_resume_probe: Option<JoinHandle<Option<bool>>>,
    gemini_resume_supported: Option<bool>,
    resume_picker: Option<ResumePicker>,
    history_scan: Option<JoinHandle<Vec<ChatSummary>>>,
    active_run: Option<ActiveRun>,
    composer_focus: ComposerFocus,
    session_selection: usize,
    prepared_session: Option<PreparedNativeSession>,
    /// A provider session the user detached from with the detach key. Unlike a
    /// prewarm, this holds a live process the user stepped away from mid-session,
    /// so it is kept apart from the disposable prewarm slot and survives sending
    /// further Ducky messages — pressing Enter on it returns to where they were.
    detached_session: Option<PreparedNativeSession>,
    session_input_tokens: u64,
    session_output_tokens: u64,
    /// Messages the user sent while a turn was still running. A turn owns the
    /// provider for its whole length, so these wait their turn and are sent, in
    /// order, as the current one finishes.
    queued: Vec<String>,
    /// Example prompt shown, ghosted, in the empty composer. Chosen once per
    /// run rather than per frame so it does not shuffle under the user while
    /// they type.
    composer_hint: &'static str,
}

pub async fn run(orchestrator: &Orchestrator, cwd: PathBuf) -> Result<()> {
    let mut terminal = ratatui::init();
    let result = App::new(orchestrator, cwd).run(&mut terminal).await;
    ratatui::restore();
    result
}

impl<'a> App<'a> {
    fn new(orchestrator: &'a Orchestrator, cwd: PathBuf) -> Self {
        Self {
            orchestrator,
            catalog: orchestrator.catalog().clone(),
            conversation: Conversation::new(cwd.clone()),
            cwd,
            entries: vec![Entry::Status(WELCOME.into())],
            input: String::new(),
            cursor: 0,
            active_provider: None,
            active_model: None,
            reviewer_model: None,
            details: false,
            activity: "Primary: idle  ·  Sub-agents: enabled".into(),
            status: "ready".into(),
            scroll: ScrollState::Follow,
            quit: false,
            completion: 0,
            panel: None,
            provider_statuses: BTreeMap::new(),
            quota: BTreeMap::new(),
            observed_usage: BTreeMap::new(),
            statistics: orchestrator.statistics().unwrap_or_default(),
            usage_activity: Activity::default(),
            status_refreshed_at: None,
            status_refresh: None,
            gemini_resume_probe: None,
            gemini_resume_supported: None,
            resume_picker: None,
            trust_dialog: None,
            interaction_dialog: None,
            interaction_responses: None,
            history_scan: None,
            active_run: None,
            composer_focus: ComposerFocus::Input,
            session_selection: 0,
            prepared_session: None,
            detached_session: None,
            session_input_tokens: 0,
            session_output_tokens: 0,
            queued: Vec::new(),
            composer_hint: composer::random_hint(),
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
            // A message the user sent mid-turn waits here until the provider is
            // free, then goes out on its own.
            if !self.quit {
                redraw |= self.send_queued(terminal).await?;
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
        // A session the user detached from is resized too, so returning to it
        // after a terminal resize does not hand back a mislaid-out screen.
        if let Some(detached) = self.detached_session.as_ref() {
            detached.resize(size);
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
        if self.interaction_dialog.is_some() {
            self.interaction_key(key);
            return Ok(());
        }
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
                        .min(self.provider_sessions().len().saturating_sub(1));
                }
                KeyCode::Enter => {
                    self.open_session_at(self.session_selection, terminal).await;
                }
                // The session strip is a shortcut, not a modal control. Keep
                // the draft available: a printable or editing key returns to
                // the composer and is handled below in the same keypress.
                KeyCode::Char(_)
                | KeyCode::Backspace
                | KeyCode::Delete
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::Tab
                | KeyCode::BackTab => {
                    self.composer_focus = ComposerFocus::Input;
                }
                _ => {}
            }
            if self.composer_focus == ComposerFocus::Sessions {
                return Ok(());
            }
        }
        let suggestions = self.suggestions();
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => {
                self.input.clear();
                self.cursor = 0;
                self.completion = 0;
            }
            // Terminals disagree about Shift+Tab: some send `BackTab`, some send
            // a shifted `Tab`. Both mean the same thing, and neither may be
            // mistaken for the completion key.
            (KeyCode::BackTab, _) => self.cycle_approval(),
            (KeyCode::Tab, modifiers) if modifiers.contains(KeyModifiers::SHIFT) => {
                self.cycle_approval()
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
            // Down is overloaded: it scrolls the transcript, and once there is
            // nothing left to scroll it hands focus to the session strip so the
            // provider chat can be opened. Keep an in-progress draft intact;
            // the strip is a shortcut rather than a separate input mode.
            // `Follow` is the bottom, so the transcript is always read to the
            // end before the strip takes a key.
            (KeyCode::Down, _)
                if self.scroll == ScrollState::Follow && !self.provider_sessions().is_empty() =>
            {
                self.session_selection = self.provider_sessions().len() - 1;
                self.composer_focus = ComposerFocus::Sessions;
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
    fn spinner(&self) -> &'static str {
        const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let elapsed = self
            .active_run
            .as_ref()
            .map(|run| run.started_at.elapsed().as_millis())
            .unwrap_or_default();
        FRAMES[(elapsed / 100) as usize % FRAMES.len()]
    }

    fn draw(&self, frame: &mut Frame) {
        let area = frame.area();
        if let Some(dialog) = &self.interaction_dialog {
            // Sized to the question and pinned to the bottom, so the transcript
            // above — the tool call and its "waiting on you" line — stays on
            // screen and the approval reads as part of it.
            let dialog_area = interaction_area(area, dialog);
            let above = Rect {
                height: dialog_area.y.saturating_sub(area.y),
                ..area
            };
            if above.height > 0 {
                self.draw_transcript(frame, above);
            }
            return self.draw_interaction_dialog(frame, dialog, dialog_area);
        }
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
}
