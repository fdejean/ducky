//! The full-screen terminal interface.

pub mod picker;

pub mod chat;
mod clipboard;
pub mod command;
pub mod composer;
mod diff;
mod editor;
pub mod format;
pub mod gauge;
#[cfg(any(test, feature = "harness"))]
pub mod harness;
pub mod interaction;
mod logo;
mod markdown;
mod mention;
mod motion;
mod mouse;
mod notify;
pub mod pages;
pub mod panel;
mod paste;
mod restore;
pub mod screen;
pub mod session;
pub mod stats;
pub mod theme;
mod toast;
pub mod transcript;
pub mod trust;
mod workspace;

use chat::*;
use command::*;
use composer::*;
use diff::state::Diff;
use format::*;
use gauge::*;
use interaction::*;
use mention::*;
use panel::*;
use paste::*;
use restore::*;
use screen::Screen;
use stats::*;
use theme::*;
use toast::*;
use transcript::*;
use trust::*;

use crate::{
    Orchestrator, ProviderId,
    agent::tree::{Agent, AgentRun, Node, RunRole, State},
    agent::{
        event::{FileChange, RunEvent, ToolOutcome},
        interaction::InteractionResponse,
    },
    history::{ChatSummary, HistoryIndex, HistoryScope},
    orchestrator::{ChatProgress, ChatRequest, ChatResult},
    provider::approval::ApprovalMode,
    provider::catalog::{ModelCatalog, ModelTier, SelectionMode},
    provider::handoff::{DETACH_KEY, PreparedNativeSession, SessionOutcome},
    provider::metadata::{ModelIdentity, extract_model_metadata, extract_session_id},
    rewind::{self, Changes, Checkpoint},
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
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{
        Block, BorderType, Borders, Clear, List, ListItem, ListState, Padding, Paragraph,
        Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap,
    },
};
use std::{
    cell::{Cell, RefCell},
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

impl<'a> App<'a> {
    /// Half the transcript's height, which is what a page key moves.
    ///
    /// Half rather than the whole of it because a page that turns completely
    /// leaves nothing to read the new text against: the overlap is how you know
    /// where you were. At least one line, so a terminal too short to have a half
    /// page still scrolls.
    fn half_page(&self) -> u16 {
        (self.measured.borrow().height / 2).max(1)
    }

    /// The entries a message jump stops at: the conversation itself.
    ///
    /// Status cards are Ducky talking about its own state — the welcome, a help
    /// card, a routing report. They are worth reading where they sit and not
    /// worth stopping at on the way to something somebody said.
    fn messages(&self) -> Vec<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| matches!(entry, Entry::User { .. } | Entry::Run(_)))
            .map(|(index, _)| index)
            .collect()
    }

    /// Put the transcript where `entry` starts, and mark it.
    ///
    /// The message's first row goes to the top of the viewport, which is where
    /// you would have scrolled it to read it. A message near the end cannot get
    /// there — there is not enough conversation below it to push it up — so it
    /// lands as close as the bottom allows, which is what `Follow` already is.
    fn show_message(&mut self, entry: usize) {
        let measured = self.measured.borrow();
        let Some(top) = measured.anchors.get(entry).copied() else {
            return; // nothing has been drawn yet, so there is nowhere to go
        };
        let maximum = measured.maximum_scroll();
        self.scroll = if top >= maximum {
            ScrollState::Follow
        } else {
            ScrollState::Manual {
                line: measured
                    .line_anchors
                    .partition_point(|row| *row <= top)
                    .saturating_sub(1),
                wrapped: 0,
            }
        };
        self.focused = Some(entry);
    }

    /// Step to the message before the focused one, starting from the newest.
    fn focus_previous_message(&mut self) {
        self.transcript_selection.borrow_mut().take();
        let messages = self.messages();
        let position = match self.focused {
            Some(focused) => messages.iter().position(|entry| *entry == focused),
            None => None,
        };
        let target = match position {
            // Already at the oldest: stay there rather than wrap. A walk that
            // wraps is a walk you cannot tell the end of.
            Some(0) => return,
            Some(index) => messages[index - 1],
            // Not walking yet. The newest message is where the transcript
            // already is, so the first step back goes to the one before it.
            None => match messages.len() {
                0 => return,
                1 => messages[0],
                length => messages[length - 2],
            },
        };
        self.show_message(target);
    }

    /// Step to the message after the focused one, and off the end back into
    /// following the conversation.
    fn focus_next_message(&mut self) {
        self.transcript_selection.borrow_mut().take();
        let messages = self.messages();
        let Some(focused) = self.focused else {
            return; // not walking: Down is the transcript's, as it always was
        };
        let Some(index) = messages.iter().position(|entry| *entry == focused) else {
            return;
        };
        match messages.get(index + 1) {
            Some(next) => self.show_message(*next),
            // Past the newest is the live conversation, which is where someone
            // walking forward is heading.
            None => self.follow_conversation(),
        }
    }

    /// What a tabbed terminal shows for this window.
    ///
    /// The directory, not "ducky": somebody with four of these open needs to
    /// tell them apart, and all four are Ducky. The bullet is the half that
    /// earns the escape — which tab is still working — and it answers, from the
    /// tab bar, the question the desktop notification answers when it stops
    /// being true.
    fn window_title(&self) -> String {
        let project = self
            .cwd
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("ducky");
        match (self.active_run.is_some(), self.footer_provider()) {
            (true, Some(provider)) => format!("● {project} · {provider}"),
            (true, None) => format!("● {project}"),
            (false, _) => format!("{project} · ducky"),
        }
    }

    /// Tell the terminal what this window is, if it has changed.
    fn refresh_title(&mut self) {
        let title = self.window_title();
        if title == self.title {
            return;
        }
        let _ = notify::set_title(&title);
        self.title = title;
    }

    /// Stop walking and go back to the bottom, where new text arrives.
    fn follow_conversation(&mut self) {
        self.focused = None;
        self.scroll = ScrollState::Follow;
    }

    /// Scrolling by hand is the end of a walk: the mark described a message the
    /// user has now moved away from.
    fn scroll_up(&self, lines: u16) -> ScrollState {
        let measured = self.measured.borrow();
        measured.anchor(measured.offset(self.scroll).saturating_sub(lines))
    }

    fn scroll_down(&self, lines: u16) -> ScrollState {
        let measured = self.measured.borrow();
        let top = measured.offset(self.scroll).saturating_add(lines);
        if top >= measured.maximum_scroll() {
            ScrollState::Follow
        } else {
            measured.anchor(top)
        }
    }

    fn scroll_by_hand(&mut self, scroll: ScrollState) {
        self.transcript_selection.borrow_mut().take();
        self.focused = None;
        self.scroll = scroll;
    }
}

/// How long a first Ctrl+C keeps counting, so that a second one means "leave".
///
/// Long enough to be a deliberate answer to the hint, short enough that a
/// Ctrl+C minutes later is not still half of an exit nobody remembers starting.
const DOUBLE_CTRL_C_TIMEOUT: Duration = Duration::from_secs(2);

/// Ctrl+C, which both keyboard readers have to recognise before dispatching.
fn is_ctrl_c(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL
}

struct App<'a> {
    orchestrator: &'a Orchestrator,
    catalog: ModelCatalog,
    cwd: PathBuf,
    trust_dialog: Option<TrustDialog>,
    /// Production startup policy; fixtures opt in without reading host trust.
    workspace_trust_required: bool,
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
    transcript_view: RefCell<Option<mouse::TranscriptView>>,
    transcript_selection: RefCell<Option<mouse::TextSelection>>,
    #[cfg(any(test, feature = "harness"))]
    clipboard_writes: bool,
    #[cfg(any(test, feature = "harness"))]
    clipboard_offers: Vec<String>,
    /// Where a selection was started from, while one is being made. The selected
    /// range is `anchor..cursor`, in whichever order they fall.
    anchor: Option<usize>,
    /// Where the user is in their prompt history, while they are walking it.
    /// `None` whenever they are drafting rather than browsing.
    history: Option<HistoryBrowse>,
    /// Steps back for the draft, oldest first, and the steps forward that an
    /// undo has made available again.
    undo: Vec<Draft>,
    redo: Vec<Draft>,
    /// The kind of edit currently being gathered into a single undo step, if a
    /// run of them is underway.
    coalescing: Option<EditKind>,
    active_provider: Option<ProviderId>,
    active_model: Option<ModelIdentity>,
    reviewer_model: Option<ModelIdentity>,
    details: Details,
    /// Whether each message says when it happened. Off by default: the time is
    /// what you want when you come back to a conversation, and clutter while you
    /// are having it.
    timestamps: bool,
    /// Whether anything moves on its own. See [`crate::config::InterfaceConfig`].
    animations: bool,
    /// The welcome duck gets a brief hello before it settles into its resting pose.
    startup_started_at: Instant,
    motion: Cell<motion::Motion>,
    activity: String,
    status: String,
    scroll: ScrollState,
    quit: bool,
    completion: usize,
    completion_navigated: Option<String>,
    completion_popup: RefCell<Option<mouse::CompletionPopup>>,
    /// Escape hides suggestions for this draft; editing it opens them again.
    dismissed_completion: Option<String>,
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
    resume_picker: Option<ResumePicker>,
    workspace_dialog: Option<workspace::WorkspaceDialog>,
    worktrees: bool,
    workspace_ready: bool,
    history_scan: Option<JoinHandle<Vec<ChatSummary>>>,
    native_history: Arc<HistoryIndex>,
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
    queued: Vec<Pending>,
    /// Which queued message the strip is pointing at, while it has focus.
    queue_selection: usize,
    /// Transient one-line reports, oldest first. Not conversation, so they never
    /// reach `entries`.
    toasts: Vec<Toast>,
    /// The diff viewer, while it is open. It owns the whole screen.
    diff: Option<Diff>,
    /// Example prompt shown, ghosted, in the empty composer. Chosen once per
    /// run rather than per frame so it does not shuffle under the user while
    /// they type.
    composer_hint: &'static str,
    /// Every paste of the session that a chip stands in for, kept for as long as
    /// the session lasts.
    ///
    /// Nothing is dropped, deliberately. A chip is expanded only as its message
    /// goes out, and until then it can be undone back into the draft, queued
    /// behind a running turn, or simply sat in the box for an hour. A body
    /// dropped while a chip naming it is still reachable would send the user the
    /// placeholder instead of their text — the one failure this must not have.
    /// What is held is what the user pasted, which their terminal had in memory
    /// anyway.
    pastes: Vec<Pasted>,
    image_pastes: Vec<paste::ImagePaste>,
    clipboard_paste: Option<clipboard::Paste>,
    clipboard_reads: bool,
    native_cli_enabled: bool,
    /// The working directory's files, relative to it, for completing an
    /// `@`-mention. Rebuilt each time an `@` is typed and never otherwise: it
    /// answers "what could be completed", which is a question nobody is asking
    /// until they open a mention. See [`mention`].
    files: Vec<String>,
    /// What the last frame measured of the transcript. See [`Measured`].
    measured: RefCell<Measured>,
    /// The message a jump last landed on, marked in the transcript's margin.
    ///
    /// A highlight rather than a mode: `scroll` stays the one authority on where
    /// the transcript sits, and scrolling by hand puts this down, because the
    /// user has gone somewhere the mark no longer describes.
    focused: Option<usize>,
    /// The title the terminal was last given, so a frame that changes nothing
    /// does not send an escape sequence to say so.
    title: String,
    /// The working tree as it stood before the running turn, and the untracked
    /// files that were already lying about. Taken when a provider is about to be
    /// let at the files, so that what the turn changed can be told apart from
    /// what you changed. See [`crate::rewind`].
    checkpoint: Option<(Checkpoint, Vec<String>)>,
    /// What the turn that just ended changed, waiting to be written down with
    /// it. Captured in `send`, because it has to be read off disk before the
    /// next turn touches anything, and `record_turn` cannot await.
    changed: Option<Changes>,
    /// When the first Ctrl+C of a possible double-press was seen, if it is still
    /// recent enough for a second one to mean "leave".
    ///
    /// One field rather than a flag beside a time: "armed" *is* "there is a
    /// recent enough press", and two fields can disagree about it.
    ///
    /// Ctrl+C used to be the way out. It stopped being one so that a half-typed
    /// prompt could be thrown away without also throwing away the session —
    /// but that left the exit on Ctrl+D alone, which only works from an empty
    /// composer, so a user with a draft they no longer wanted had no key that
    /// left. Double-press gives the exit back without giving back the accident:
    /// the first press still only clears, and says on screen what a second one
    /// would do.
    ctrl_c_armed: Option<Instant>,
}

/// What the draw measured of the transcript, for the keys that need a geometry
/// the handler is never given.
///
/// The layout that decides any of this lives in `draw_chat` and depends on what
/// else is on screen — the queue strip, the completion popup, the metrics rows.
/// A second copy of that sum in the key handler would be a second thing to keep
/// right, and it would be the one that was wrong.
#[derive(Default)]
struct Measured {
    /// Rows the transcript's viewport had.
    height: u16,
    /// The row each entry's block starts at, in wrapped rows from the top, with
    /// one extra on the end holding the total. Entry `k` occupies
    /// `anchors[k]..anchors[k + 1]`, which is what lets a jump land on it and a
    /// mark span it.
    anchors: Vec<u16>,
    /// Wrapped start of each logical text line, used to anchor manual reading.
    line_anchors: Vec<u16>,
}

impl Measured {
    fn anchor(&self, top: u16) -> ScrollState {
        let line = self
            .line_anchors
            .partition_point(|row| *row <= top)
            .saturating_sub(1);
        ScrollState::Manual {
            line,
            wrapped: top.saturating_sub(self.line_anchors.get(line).copied().unwrap_or(0)),
        }
    }

    fn offset(&self, state: ScrollState) -> u16 {
        match state {
            ScrollState::Follow => self.maximum_scroll(),
            ScrollState::Manual { line, wrapped } => {
                let start = self.line_anchors.get(line).copied().unwrap_or(0);
                let end = self
                    .line_anchors
                    .get(line + 1)
                    .copied()
                    .unwrap_or(self.rows());
                start
                    .saturating_add(wrapped.min(end.saturating_sub(start).saturating_sub(1)))
                    .min(self.maximum_scroll())
            }
        }
    }

    /// The transcript's whole wrapped height.
    fn rows(&self) -> u16 {
        self.anchors.last().copied().unwrap_or(0)
    }

    /// The furthest the transcript can scroll: the point where its last line is
    /// on the last row.
    fn maximum_scroll(&self) -> u16 {
        self.rows().saturating_sub(self.height)
    }
}

/// Options for an interactive launch. Worktrees are enabled for new sessions.
pub struct StartupOptions {
    pub resume: Option<String>,
    pub worktrees: bool,
}

impl Default for StartupOptions {
    fn default() -> Self {
        Self {
            resume: None,
            worktrees: true,
        }
    }
}

/// The saved conversation to mention after restoring the terminal.
pub struct ExitReceipt {
    pub session_id: Option<String>,
}

pub async fn run(orchestrator: &Orchestrator, cwd: PathBuf) -> Result<()> {
    let receipt = run_with_options(orchestrator, cwd, StartupOptions::default()).await?;
    if let Some(id) = receipt.session_id {
        println!("Resume this session: ducky --resume {id}");
    }
    Ok(())
}

pub async fn run_with_options(
    orchestrator: &Orchestrator,
    cwd: PathBuf,
    options: StartupOptions,
) -> Result<ExitReceipt> {
    // Fail before entering the alternate screen when the requested id is invalid.
    if let Some(id) = &options.resume {
        orchestrator.load_conversation(id)?;
    }
    set_appearance(orchestrator.config().interface.appearance);
    let mut app = App::new(orchestrator, cwd);
    app.workspace_trust_required = true;
    app.worktrees = options.worktrees;
    let resuming = options.resume.is_some();
    if let Some(id) = options.resume {
        app.restore_conversation(&id).await;
    } else {
        app.workspace_ready = false;
    }
    let mut terminal = ratatui::init();
    // After the screen is up, because the first thing a new session does is
    // ask: the worktree waits on the workspace question, and the question is a
    // dialog. See `prepare_workspace`.
    if resuming {
        app.check_workspace_trust();
    } else {
        app.prepare_workspace().await;
    }
    // Guards, not calls: each of these is a terminal mode Ducky has to hand
    // back, and a panic mid-session has to hand them back too. Ratatui's own
    // panic hook covers the alternate screen and raw mode and nothing else.
    let mouse_capture = mouse::Capture::new();
    let paste_capture = paste::Capture::new();
    let title = notify::TitleLease::new();
    let result = app.run(&mut terminal).await;
    drop(title);
    drop(paste_capture);
    drop(mouse_capture);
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
            anchor: None,
            transcript_view: RefCell::new(None),
            transcript_selection: RefCell::new(None),
            #[cfg(any(test, feature = "harness"))]
            clipboard_writes: !cfg!(test),
            #[cfg(any(test, feature = "harness"))]
            clipboard_offers: Vec::new(),
            history: None,
            undo: Vec::new(),
            redo: Vec::new(),
            coalescing: None,
            active_provider: None,
            active_model: None,
            reviewer_model: None,
            details: Details::default(),
            timestamps: false,
            animations: orchestrator.config().interface.animations,
            startup_started_at: Instant::now(),
            motion: Cell::new(motion::Motion::default()),
            activity: "Primary: idle  ·  Sub-agents: enabled".into(),
            status: "ready".into(),
            scroll: ScrollState::Follow,
            quit: false,
            completion: 0,
            completion_navigated: None,
            completion_popup: RefCell::new(None),
            dismissed_completion: None,
            panel: None,
            provider_statuses: BTreeMap::new(),
            quota: BTreeMap::new(),
            observed_usage: BTreeMap::new(),
            statistics: orchestrator.statistics().unwrap_or_default(),
            usage_activity: Activity::default(),
            status_refreshed_at: None,
            status_refresh: None,
            resume_picker: None,
            workspace_dialog: None,
            worktrees: false,
            workspace_ready: true,
            trust_dialog: None,
            workspace_trust_required: false,
            interaction_dialog: None,
            interaction_responses: None,
            history_scan: None,
            native_history: Arc::new(HistoryIndex::from_home()),
            active_run: None,
            composer_focus: ComposerFocus::Input,
            session_selection: 0,
            queue_selection: 0,
            toasts: Vec::new(),
            diff: None,
            prepared_session: None,
            detached_session: None,
            session_input_tokens: 0,
            session_output_tokens: 0,
            queued: Vec::new(),
            composer_hint: composer::random_hint(),
            pastes: Vec::new(),
            image_pastes: Vec::new(),
            clipboard_paste: None,
            clipboard_reads: !cfg!(test),
            native_cli_enabled: !cfg!(test),
            files: Vec::new(),
            measured: RefCell::default(),
            focused: None,
            title: String::new(),
            checkpoint: None,
            changed: None,
            ctrl_c_armed: None,
        }
    }

    /// Ctrl+C, in both readers: clear the composer, or leave if this is the
    /// second press in a row. Answers whether Ducky is leaving.
    ///
    /// The clearing is `composer_key`'s, not a second copy of it here: Ctrl+C is
    /// already an editing key (see `composer.rs`), and the only thing this adds
    /// is what a *repeated* one means.
    pub(super) fn ctrl_c(&mut self, key: KeyEvent) -> bool {
        if self.copy_selected_text() {
            self.ctrl_c_armed = None;
            return false;
        }
        if self
            .ctrl_c_armed
            .is_some_and(|first| first.elapsed() < DOUBLE_CTRL_C_TIMEOUT)
        {
            self.quit = true;
            return true;
        }
        self.toast(ToastLevel::Info, "Press Ctrl+C again to quit".to_string());
        self.ctrl_c_armed = Some(Instant::now());
        self.composer_key(key);
        false
    }

    /// Any key that is not Ctrl+C takes back a half-pressed exit.
    ///
    /// Without this, a user who pressed Ctrl+C, carried on typing, and pressed
    /// it again to clear *that* draft would leave instead — losing the very
    /// text they were trying to clear. The second press only means "leave" when
    /// nothing happened in between, which is what makes it a double-press
    /// rather than two unrelated presses that happened to be close together.
    fn keep_typing(&mut self, key: KeyEvent) {
        if !is_ctrl_c(key) {
            self.ctrl_c_armed = None;
        }
    }

    /// Forget a first Ctrl+C that was never followed up, and say whether
    /// anything changed — the hint it put on screen has to come down with it.
    fn disarm_ctrl_c(&mut self) -> bool {
        let expired = self
            .ctrl_c_armed
            .is_some_and(|first| first.elapsed() >= DOUBLE_CTRL_C_TIMEOUT);
        if expired {
            self.ctrl_c_armed = None;
        }
        expired
    }

    fn focus_gained(&mut self, screen: &mut dyn Screen) -> std::io::Result<()> {
        screen.focus_gained(&mut |frame| self.draw(frame))
    }

    async fn run(mut self, screen: &mut dyn Screen) -> Result<ExitReceipt> {
        self.refresh_status();
        screen.render(&mut |frame| self.draw(frame))?;
        let mut startup_frame = self.startup_animation_frame();
        let mut motion_frame = self.motion.get().frame(self.animations, Instant::now());
        while !self.quit {
            let mut redraw = self.finish_status_refresh().await;
            redraw |= self.finish_history_scan().await;
            // A toast going out is a change to the screen that nobody pressed a
            // key for, and this loop only paints when something has happened.
            redraw |= self.expire_toasts();
            // A first Ctrl+C that was never followed up stops counting, and the
            // hint it raised has to come down with it.
            redraw |= self.disarm_ctrl_c();
            let next_startup_frame = self.startup_animation_frame();
            redraw |= next_startup_frame != startup_frame;
            startup_frame = next_startup_frame;
            let next_motion_frame = self.motion.get().frame(self.animations, Instant::now());
            redraw |= next_motion_frame != motion_frame;
            motion_frame = next_motion_frame;
            // Drain every pending event. A resize must repaint on its own, so it
            // cannot wait for the next keypress to reach `draw`.
            while event::poll(Duration::from_millis(16))? {
                match event::read()? {
                    Event::Key(key) => {
                        self.key(key, screen).await?;
                        redraw = true;
                    }
                    // Text, arriving all at once because the terminal was asked
                    // to say so. It is never a key: the newlines in it are
                    // newlines, not five hundred presses of Enter.
                    Event::Paste(text) => {
                        self.paste_event(text);
                        redraw = true;
                    }
                    Event::Resize(columns, rows) => {
                        self.resize((columns, rows));
                        redraw = true;
                    }
                    Event::Mouse(mouse) => match self.mouse(mouse) {
                        mouse::MouseAction::SubmitModel => {
                            self.submit(screen).await?;
                            redraw = true;
                        }
                        mouse::MouseAction::Redraw => redraw = true,
                        mouse::MouseAction::Ignore => {}
                    },
                    Event::FocusGained => self.focus_gained(screen)?,
                    _ => {}
                }
                if self.quit {
                    break;
                }
            }
            // A message the user sent mid-turn waits here until the provider is
            // free, then goes out on its own.
            if !self.quit {
                redraw |= self.send_queued(screen).await?;
            }
            if redraw {
                // Beside the draw rather than inside it: this is the frame the
                // window is showing, and the title is what the window is called.
                // It only writes when the answer changes.
                self.refresh_title();
                screen.render(&mut |frame| self.draw(frame))?;
            }
        }
        Ok(self.close().await)
    }

    /// The end of a session: write the conversation down, and say what to type
    /// to come back to it.
    ///
    /// A session that was never used leaves nothing behind — no worktree, no
    /// branch, no row to resume — so the checkout is let go of first, and the
    /// save skips a conversation that has nothing in it.
    pub(super) async fn close(&mut self) -> ExitReceipt {
        self.discard_unused_worktree().await;
        self.save_conversation();
        let session_id = self
            .orchestrator
            .load_conversation(&self.conversation.id)
            .ok()
            .map(|saved| saved.id);
        ExitReceipt { session_id }
    }

    /// Ratatui re-measures the transcript and panel on the next `draw`, and both
    /// scroll offsets saturate against the new content height. The prewarmed
    /// provider PTY has to be told separately so its first attached frame is
    /// already laid out for the new size.
    fn resize(&mut self, size: (u16, u16)) {
        self.transcript_selection.borrow_mut().take();
        *self.transcript_view.borrow_mut() = None;
        *self.completion_popup.borrow_mut() = None;
        if let Some(prepared) = self.prepared_session.as_ref() {
            prepared.resize(size);
        }
        // A session the user detached from is resized too, so returning to it
        // after a terminal resize does not hand back a mislaid-out screen.
        if let Some(detached) = self.detached_session.as_ref() {
            detached.resize(size);
        }
    }

    async fn key(&mut self, key: KeyEvent, screen: &mut dyn Screen) -> Result<()> {
        if key.kind != KeyEventKind::Press {
            return Ok(());
        }
        self.keep_typing(key);
        // Ctrl+D is the way out, and it is checked before every modal because a
        // dialog must never be able to trap the user. It took this job from
        // Ctrl+C, which now clears the composer.
        if key.code == KeyCode::Char('d') && key.modifiers == KeyModifiers::CONTROL {
            self.quit = true;
            return Ok(());
        }
        // The diff viewer owns the whole screen while it is open, so it owns the
        // whole keyboard too — but it is not a question, so it yields to the
        // dialogs below rather than sitting over them.
        if self.diff.is_some() && self.interaction_dialog.is_none() && self.trust_dialog.is_none() {
            self.diff_key(key);
            return Ok(());
        }
        // The trust question is modal, and outranks even the picker: it is a
        // safety decision, and nothing else may run until it is answered.
        if self.interaction_dialog.is_some() {
            self.interaction_key(key);
            return Ok(());
        }
        if self.trust_dialog.is_some() {
            self.trust_key(key, screen).await?;
            return Ok(());
        }
        if self.workspace_dialog.is_some() {
            self.workspace_key(key).await;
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
        // Below every modal, and deliberately: unlike Ctrl+D, Ctrl+C is not the
        // key that must never be trapped. It clears the composer, and there is
        // no composer to clear while a dialog, the picker or the panel has the
        // screen — so those keep it, and it means "leave" only out here.
        if is_ctrl_c(key) {
            self.ctrl_c(key);
            return Ok(());
        }
        if key.code == KeyCode::Char('o') && key.modifiers == KeyModifiers::CONTROL {
            self.open_latest_session(None, screen).await;
            return Ok(());
        }
        if key.code == KeyCode::Char('p') && key.modifiers == KeyModifiers::CONTROL {
            self.open_command_palette();
            return Ok(());
        }
        // Ctrl+X, next to Ctrl+O: the two keys that hand Ducky's screen to
        // another program. Readline spells this Ctrl+X Ctrl+E, and Ducky has no
        // chords to spell it with.
        if key.code == KeyCode::Char('x') && key.modifiers == KeyModifiers::CONTROL {
            self.open_editor(screen);
            return Ok(());
        }
        // An explicit way out of any draft or completion list, below modals.
        if key.code == KeyCode::F(3) {
            self.focus_sessions();
            return Ok(());
        }
        // Ctrl+Q reaches the queued strip, and the strip owns the keyboard once
        // it has focus.
        if self.composer_focus == ComposerFocus::Queued
            || (key.code == KeyCode::Char('q') && key.modifiers == KeyModifiers::CONTROL)
        {
            self.queued_key(key);
            return Ok(());
        }
        if self.composer_focus == ComposerFocus::Sessions {
            match key.code {
                KeyCode::Esc | KeyCode::Up => {
                    self.composer_focus = ComposerFocus::Input;
                    return Ok(());
                }
                KeyCode::Left => {
                    self.session_selection = self.session_selection.saturating_sub(1);
                }
                KeyCode::Right | KeyCode::Down => {
                    self.session_selection = (self.session_selection + 1)
                        .min(self.provider_sessions().len().saturating_sub(1));
                }
                KeyCode::Enter => {
                    self.open_session_at(self.session_selection, screen).await;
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
        if self.dismiss_text_selection(key) {
            return Ok(());
        }
        let completions = self.completions();
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) if !completions.is_empty() => {
                self.dismissed_completion = Some(self.input.clone());
            }
            // Esc no longer clears the composer — it only stops a turn, which is
            // the other keyboard reader's job (see `running_key`). The two used
            // to share this key, which meant the gesture for "stop the agent"
            // also silently threw away whatever the user had typed. Ctrl+C
            // clears now.
            // Terminals disagree about Shift+Tab: some send `BackTab`, some send
            // a shifted `Tab`. Both mean the same thing, and neither may be
            // mistaken for the completion key.
            (KeyCode::BackTab, _) => self.cycle_approval(),
            (KeyCode::Tab, modifiers) if modifiers.contains(KeyModifiers::SHIFT) => {
                self.cycle_approval()
            }
            // F1 is help everywhere, and this is the one key somebody who knows
            // nothing about Ducky already knows.
            (KeyCode::F(1), _) => self.help_card(),
            // The sibling of Shift+Tab: how much effort this turn is worth,
            // beside how much autonomy it gets. A function key because every
            // chord a composer can spare is spoken for, and because this is a
            // setting rather than an edit.
            (KeyCode::F(2), _) => self.cycle_tier(),
            (KeyCode::Tab, _) => self.apply_completion(&completions),
            // A modified Enter is a newline, and has to be caught before the
            // bare Enter that submits.
            (KeyCode::Enter, modifiers)
                if modifiers.intersects(
                    KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL,
                ) =>
            {
                self.composer_key(key);
            }
            (KeyCode::Enter, _) => {
                if self.accept_model_completion(&completions) {
                    self.submit(screen).await?
                } else if self.enter_completes(&completions) {
                    self.apply_completion(&completions)
                } else {
                    self.submit(screen).await?
                }
            }
            (KeyCode::Up, _) if !completions.is_empty() => {
                self.completion = self.completion.saturating_sub(1);
                self.completion_navigated = Some(self.input.clone());
            }
            (KeyCode::Down, _) if !completions.is_empty() => {
                self.completion = (self.completion + 1).min(completions.len() - 1);
                self.completion_navigated = Some(self.input.clone());
            }
            // The single-line nudge, and the jump by message. Both sit ahead of
            // the arrows below, which answer to four other things and would
            // otherwise swallow the chord — and a modifier is what keeps them
            // out of their way, since the bare arrows have no room left to mean
            // one more thing.
            (KeyCode::Up, modifiers) if modifiers.contains(KeyModifiers::CONTROL) => {
                self.scroll_by_hand(self.scroll_up(1))
            }
            (KeyCode::Down, modifiers) if modifiers.contains(KeyModifiers::CONTROL) => {
                self.scroll_by_hand(self.scroll_down(1))
            }
            (KeyCode::Up, modifiers) if modifiers.contains(KeyModifiers::ALT) => {
                self.focus_previous_message()
            }
            (KeyCode::Down, modifiers) if modifiers.contains(KeyModifiers::ALT) => {
                self.focus_next_message()
            }
            // Up and Down are asked for by four things at once, so they are
            // resolved in the order the user most likely meant:
            //
            // 1. the completion list, when one is open (above);
            // 2. the history walk, once it is underway — leaving it is Down past
            //    the newest prompt, or typing;
            // 3. inside a draft that has more than one line;
            // 4. starting a history walk, but only from an empty box, so that a
            //    draft is never what Up costs;
            // 5. scrolling the transcript, as before.
            (KeyCode::Up, _) if self.browsing_history() => self.history_previous(),
            (KeyCode::Down, _) if self.browsing_history() => self.history_next(),
            (KeyCode::Up, _) if self.is_multiline() => self.move_line_up(),
            (KeyCode::Down, _)
                if self
                    .input
                    .chars()
                    .skip(self.cursor)
                    .any(|character| character == '\n') =>
            {
                self.move_line_down()
            }
            (KeyCode::Up, _)
                if self.input.is_empty()
                    && self.has_history()
                    && matches!(self.scroll, ScrollState::Follow) =>
            {
                self.history_previous()
            }
            (KeyCode::Up, _) => self.scroll_by_hand(self.scroll_up(2)),
            // Down is overloaded: it scrolls the transcript, and once there is
            // nothing left to scroll it hands focus to the session strip so the
            // provider chat can be opened. Keep an in-progress draft intact;
            // the strip is a shortcut rather than a separate input mode.
            // `Follow` is the bottom, so the transcript is always read to the
            // end before the strip takes a key.
            (KeyCode::Down, _)
                if self.scroll == ScrollState::Follow && !self.provider_sessions().is_empty() =>
            {
                self.focus_sessions();
            }
            (KeyCode::Down, _) => self.scroll_by_hand(self.scroll_down(2)),
            // A page of the terminal the user actually has, rather than the flat
            // 12 rows this moved before — which was a page on nobody's screen.
            (KeyCode::PageUp, _) => self.scroll_by_hand(self.scroll_up(self.half_page())),
            (KeyCode::PageDown, _) => self.scroll_by_hand(self.scroll_down(self.half_page())),
            // Everything left is editing, and is shared with the mid-turn reader
            // so the composer behaves the same in both.
            _ => {
                self.composer_key(key);
            }
        }
        Ok(())
    }
    /// The glyph on a running agent.
    ///
    /// Still, when animations are off — and still means *one glyph*, not a
    /// blank: the thing it says is "this is running", and that is as true at
    /// rest. What is dropped is the movement, not the meaning.
    fn spinner(&self) -> &'static str {
        const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        if !self.animations {
            return "⠿";
        }
        let elapsed = self
            .active_run
            .as_ref()
            .map(|run| run.started_at.elapsed().as_millis())
            .unwrap_or_default();
        FRAMES[(elapsed / 100) as usize % FRAMES.len()]
    }

    /// The startup duck bobs for a moment, then settles into the welcome pose.
    /// Every frame has the same five rows, so the composer never jumps as it
    /// comes to life.
    pub(super) fn startup_duck(&self) -> &'static [&'static str; 5] {
        const FRAMES: [[&str; 5]; 4] = [
            [
                "          ",
                "  _       ",
                ">(o )___  ",
                " ( ._> /  ",
                "  `---'   ",
            ],
            [
                "  _       ",
                ">(o )___  ",
                " ( ._> /  ",
                "  `---'   ",
                "          ",
            ],
            [
                "          ",
                "  _       ",
                ">(o )___  ",
                " ( ._> \\  ",
                "  `---'   ",
            ],
            [
                "  _       ",
                ">(o )___  ",
                " ( ._> \\  ",
                "  `---'   ",
                "          ",
            ],
        ];
        &FRAMES[self.startup_animation_frame().unwrap_or(0)]
    }

    /// A short hello should not keep redrawing an idle terminal indefinitely.
    fn startup_animation_frame(&self) -> Option<usize> {
        const FRAME_MILLIS: u128 = 100;
        const FRAMES: usize = 4;
        const DURATION_MILLIS: u128 = FRAME_MILLIS * FRAMES as u128;
        self.animations
            .then(|| self.startup_started_at.elapsed().as_millis())
            .filter(|elapsed| *elapsed < DURATION_MILLIS)
            .map(|elapsed| (elapsed / FRAME_MILLIS) as usize % FRAMES)
    }

    /// How many 100ms ticks pass before a running turn repaints with nothing new
    /// to show.
    ///
    /// Every one of them to move the spinner and the elapsed clocks; every tenth
    /// when nothing is moving, which is as often as a clock counting seconds
    /// needs. The clock is information and keeps going either way — only the
    /// animation stops.
    ///
    /// This counts ticks rather than slowing the tick, because **the tick is
    /// also how Esc is heard** mid-turn (`running_cancel_requested`). A cancel
    /// that takes a second to land is a cancel the user presses twice.
    fn repaint_every(&self) -> u32 {
        if self.animations { 1 } else { 10 }
    }

    fn draw(&self, frame: &mut Frame) {
        *self.completion_popup.borrow_mut() = None;
        let area = frame.area();
        if let Some(panel) = &self.panel {
            self.observe_surface(motion::Surface::Panel(panel.tab));
        }
        // Paint every cell: terminal defaults must not bleed through the theme.
        frame.render_widget(
            Block::default().style(Style::default().fg(theme().text).bg(theme().background)),
            area,
        );
        // The diff viewer is a place you go rather than a panel over the chat:
        // reviewing a change wants the whole screen. A question raised mid-turn
        // still comes through, because it is blocking a provider.
        if self.diff.is_some() && self.interaction_dialog.is_none() && self.trust_dialog.is_none() {
            self.draw_diff(frame);
            return;
        }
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
        if let Some(dialog) = &self.workspace_dialog {
            return self.draw_workspace_dialog(frame, dialog, panel_area(area));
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
