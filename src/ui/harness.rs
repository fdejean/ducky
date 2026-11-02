//! Driving the real interface from a test.
//!
//! This is the seam the end-to-end tests use. It builds the same [`App`] the
//! binary builds, feeds it real [`KeyEvent`]s through the same `App::key` the
//! event loop calls, and paints into a [`TestScreen`] the test can read back.
//!
//! **Assert on what was drawn, not on what was set.** The bug this harness
//! exists for — Up meaning both "walk the prompt history" and "scroll the
//! transcript", so the transcript could never actually be scrolled — is
//! invisible to a test that checks `app.scroll`, because `app.scroll` was
//! *correct*; the key never reached it. [`Harness::text`] is the honest
//! question: what is on the screen?
//!
//! # Shape
//!
//! Two types rather than one, because `App<'a>` borrows its `Orchestrator` and
//! a struct cannot hold both without a self-reference. The test owns the
//! [`Fixture`]; the [`Harness`] borrows it:
//!
//! ```no_run
//! # use ducky_cli::ui::harness::Fixture;
//! # async fn example() {
//! let fixture = Fixture::new();
//! let mut ducky = fixture.harness();
//! ducky.seed_prompts(["first", "second"]);
//! ducky.press(crossterm::event::KeyCode::Up).await;
//! assert!(ducky.text().contains("second"));
//! # }
//! ```
//!
//! Every method that presses a key is `async` and repaints before returning, so
//! [`text`](Harness::text) always reflects the frame the user would be looking
//! at after that keystroke.

use super::screen::TestScreen;
use super::{App, Entry};
use crate::{Config, Orchestrator, store::Store};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// The temporary world an [`App`] runs in: its own store, in its own directory.
///
/// A test must never read or write the user's real history, so the store is a
/// fresh SQLite file under a temporary directory that is deleted with the
/// fixture.
pub struct Fixture {
    /// Held for its `Drop`: the directory lives exactly as long as the fixture.
    _directory: tempfile::TempDir,
    orchestrator: Orchestrator,
    working_directory: std::path::PathBuf,
    database: std::path::PathBuf,
    ledger: std::path::PathBuf,
    quota: std::collections::BTreeMap<crate::ProviderId, crate::usage::quota::ProviderMetadata>,
    history: std::sync::Arc<crate::history::HistoryIndex>,
    /// The providers this fixture makes available, so `answering` can add to
    /// them rather than replacing the set each time.
    adapters: std::collections::BTreeMap<
        crate::ProviderId,
        std::sync::Arc<dyn crate::provider::AgentAdapter>,
    >,
}

impl Fixture {
    /// A fixture over the default configuration.
    #[must_use]
    pub fn new() -> Self {
        Self::with_config(Config::default())
    }

    /// A fixture over `config`, for the settings that change what keys do.
    #[must_use]
    pub fn with_config(config: Config) -> Self {
        let directory = tempfile::tempdir().expect("a temporary directory for the test store");
        let database = directory.path().join("ducky.db");
        let store = Store::open_at(database.clone()).expect("a fresh store in a fresh directory");
        let working_directory = directory.path().to_path_buf();
        // Git-tracked, which is the ordinary case: no provider raises a trust
        // question about a directory under version control, so a test is about
        // whatever it is about rather than about trust. A test that *wants* the
        // trust question asks for an untracked directory instead.
        std::fs::create_dir_all(working_directory.join(".git/objects"))
            .expect("mark the fixture's directory as version-controlled");
        std::fs::write(
            working_directory.join(".git/HEAD"),
            "ref: refs/heads/main\n",
        )
        .expect("give the fixture repository a valid HEAD");
        // The usage ledger too, or opening `/stats` folds in the history of
        // whoever is running the test.
        let ledger = directory.path().join("usage.db");
        Self {
            orchestrator: Orchestrator::with_store(config, true, store)
                .with_usage_database(ledger.clone())
                .with_adapters(std::collections::BTreeMap::new())
                .without_native_usage(),
            _directory: directory,
            working_directory,
            database,
            ledger,
            quota: std::collections::BTreeMap::new(),
            history: std::sync::Arc::new(crate::history::HistoryIndex::new(Vec::new())),
            adapters: std::collections::BTreeMap::new(),
        }
    }

    /// Answer every turn with `answer`, from `provider`, instead of looking for
    /// a real CLI.
    ///
    /// Returns the provider as well as the fixture so a test can ask it what it
    /// was sent. Call once per provider a test wants available.
    #[must_use]
    pub fn answering(
        self,
        provider: crate::ProviderId,
        answer: impl Into<String>,
    ) -> (Self, std::sync::Arc<ScriptedProvider>) {
        self.answering_slowly(provider, answer, std::time::Duration::ZERO)
    }

    /// Answer every turn with `answer`, but only after `takes` has passed.
    ///
    /// For the keys that only exist while a turn is running — Esc to cancel,
    /// Ctrl+C to interrupt, typing to draft the next message. See
    /// [`ScriptedProvider::taking`] for why the turn has to be slow.
    #[must_use]
    pub fn answering_slowly(
        mut self,
        provider: crate::ProviderId,
        answer: impl Into<String>,
        takes: std::time::Duration,
    ) -> (Self, std::sync::Arc<ScriptedProvider>) {
        let scripted = ScriptedProvider::taking(provider, answer, takes);
        self.adapters.insert(
            provider,
            scripted.clone() as std::sync::Arc<dyn crate::provider::AgentAdapter>,
        );
        self.orchestrator = self.orchestrator.with_adapters(self.adapters.clone());
        (self, scripted)
    }

    /// Supply an isolated adapter with protocol or failure behavior of its own.
    #[must_use]
    pub fn with_adapter(
        mut self,
        adapter: std::sync::Arc<dyn crate::provider::AgentAdapter>,
    ) -> Self {
        self.adapters.insert(adapter.id(), adapter);
        self.orchestrator = self.orchestrator.with_adapters(self.adapters.clone());
        self
    }

    /// A connection to the fixture's own usage ledger, for putting observed
    /// usage there before a panel reads it.
    #[must_use]
    pub fn usage_database(&self) -> rusqlite::Connection {
        crate::usage::open_at(&self.ledger).expect("open the fixture's own usage ledger")
    }

    /// Record one usage event against the fixture's own ledger.
    ///
    /// Like [`store`](Fixture::store), this has to happen before the panel that
    /// shows it is opened.
    pub fn seed_usage(&self, provider: crate::ProviderId, model: &str, input: u64, output: u64) {
        crate::usage::record_at(
            &self.usage_database(),
            provider,
            Some(model),
            &crate::usage::UsageSample {
                input_tokens: input,
                output_tokens: output,
                cache_tokens: 0,
                cost_usd: 0.0,
                reset_at: None,
                limit_status: None,
            },
        )
        .expect("record usage into the fixture's own ledger");
    }

    /// A second connection to the same store, for putting history there before
    /// the interface reads it.
    ///
    /// The panels read their figures once, when the interface is built — so
    /// anything a test wants them to show has to be written **before**
    /// [`harness`](Fixture::harness) is called, not after.
    #[must_use]
    pub fn store(&self) -> Store {
        Store::open_at(self.database.clone()).expect("reopen the fixture's own store")
    }

    /// The directory the interface is running in, for a test that wants to put
    /// a file there and then `@`-mention it.
    #[must_use]
    pub fn working_directory(&self) -> &std::path::Path {
        &self.working_directory
    }

    /// Make the fixture directory a real repository with one commit, so that a
    /// session can have a worktree. The marker [`new`](Fixture::new) leaves is
    /// enough for the trust question and nothing else; `git worktree add` wants
    /// the real thing. Git is run with the developer's own configuration kept
    /// out of it, so a global hook or signing key cannot reach the test.
    #[must_use]
    pub fn with_repository(self) -> Self {
        std::fs::remove_dir_all(self.working_directory.join(".git"))
            .expect("replace the fixture's marker with a repository");
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(&self.working_directory)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .output()
                .expect("git runs");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "Ducky Fixture"]);
        git(&["config", "user.email", "fixture@example.test"]);
        std::fs::write(self.working_directory.join("README"), "fixture\n")
            .expect("write a file to commit");
        git(&["add", "README"]);
        git(&["commit", "-qm", "fixture"]);
        self
    }

    /// Supply only temporary native history readers; defaults to none so a
    /// picker test cannot scan the machine's provider conversations.
    #[must_use]
    pub fn with_history(mut self, history: crate::history::HistoryIndex) -> Self {
        self.history = std::sync::Arc::new(history);
        self
    }

    /// Grant trust in the fixture's in-memory store, never in a provider file.
    #[must_use]
    pub fn with_directory_trust(self, trust: crate::trust::Trust) -> Self {
        self.orchestrator
            .answer_directory_trust(&self.working_directory, trust, false)
            .expect("record fixture trust in memory");
        self
    }

    /// Supply the provider metadata a native status refresh would have returned,
    /// without probing credentials or sessions. Seed before constructing a harness.
    #[must_use]
    pub fn with_quota(
        mut self,
        provider: crate::ProviderId,
        metadata: crate::usage::quota::ProviderMetadata,
    ) -> Self {
        self.quota.insert(provider, metadata);
        self.orchestrator.update_quota(&self.quota);
        self
    }

    /// The same account-only snapshot used by the router.
    #[must_use]
    pub fn quota_snapshot(&self) -> crate::routing::policy::QuotaSnapshot {
        self.orchestrator.quota_snapshot()
    }

    /// An interface on an 80x24 screen, the size most terminals still open at.
    #[must_use]
    pub fn harness(&self) -> Harness<'_> {
        self.harness_sized(80, 24)
    }

    /// An interface on a screen of a given size.
    ///
    /// Worth setting deliberately for anything that depends on geometry: the
    /// page keys move half the transcript's height, and a scroll test needs a
    /// transcript shorter than the conversation in it.
    #[must_use]
    pub fn harness_sized(&self, width: u16, height: u16) -> Harness<'_> {
        let mut harness = Harness {
            app: App::new(&self.orchestrator, self.working_directory.clone()),
            screen: TestScreen::new(width, height),
        };
        // Keyboard/frame assertions start after the welcome animation settles.
        // Its unit tests exercise time explicitly; wall-clock bobbing must not
        // make opening and closing a modal change an otherwise identical frame.
        harness.app.startup_started_at =
            std::time::Instant::now() - std::time::Duration::from_secs(2);
        harness.app.clipboard_writes = false;
        harness.app.clipboard_reads = false;
        harness.app.native_cli_enabled = false;
        harness.app.quota = self.quota.clone();
        harness.app.native_history = self.history.clone();
        // The geometry the scroll and jump keys read is measured during a draw,
        // so an interface that has never been painted cannot answer them.
        harness.draw();
        harness
    }
}

impl Default for Fixture {
    fn default() -> Self {
        Self::new()
    }
}

/// A provider that answers with what it was told to, and remembers what it was
/// asked.
///
/// The stand-in for a real CLI. `Orchestrator::with_adapters` is the seam it
/// goes through — the same one `orchestrator.rs`'s own tests use — so a turn
/// driven from the keyboard routes, runs, narrates and settles exactly as it
/// would against `claude`, without an executable on disk or a token spent.
pub struct ScriptedProvider {
    id: crate::ProviderId,
    answer: String,
    failure: std::sync::Mutex<Option<String>>,
    seen: std::sync::Mutex<Vec<String>>,
    modes: std::sync::Mutex<Vec<crate::provider::approval::ApprovalMode>>,
    models: std::sync::Mutex<Vec<Option<String>>>,
    resumes_seen: std::sync::Mutex<Vec<Option<String>>>,
    images_seen: std::sync::Mutex<Vec<Vec<crate::provider::ImageAttachment>>>,
    /// How long the turn takes. Zero unless a test needs the turn to still be
    /// running when it presses a key.
    takes: std::time::Duration,
    narration: std::sync::Mutex<Vec<crate::agent::event::RunEvent>>,
}

impl ScriptedProvider {
    #[must_use]
    pub fn new(id: crate::ProviderId, answer: impl Into<String>) -> std::sync::Arc<Self> {
        Self::taking(id, answer, std::time::Duration::ZERO)
    }

    /// A provider whose turn takes `takes` to answer.
    ///
    /// The interface only re-reads the keyboard while a turn is in flight, on a
    /// 100ms tick, so a turn that answers instantly is a turn no key can ever be
    /// pressed during. Anything asserting about Esc, Ctrl+C or drafting mid-turn
    /// needs the turn to last longer than a tick.
    #[must_use]
    pub fn taking(
        id: crate::ProviderId,
        answer: impl Into<String>,
        takes: std::time::Duration,
    ) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            id,
            answer: answer.into(),
            failure: std::sync::Mutex::new(None),
            seen: std::sync::Mutex::new(Vec::new()),
            modes: std::sync::Mutex::new(Vec::new()),
            models: std::sync::Mutex::new(Vec::new()),
            resumes_seen: std::sync::Mutex::new(Vec::new()),
            images_seen: std::sync::Mutex::new(Vec::new()),
            takes,
            narration: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// Fail after narration, as a transport that exits without a Finished event.
    pub fn fail_with(&self, reason: impl Into<String>) {
        *self.failure.lock().expect("scripted failure lock") = Some(reason.into());
    }

    /// Every prompt this provider was handed, in order.
    ///
    /// What a provider is *asked* is part of the contract and invisible from the
    /// outside — a reviewer must be told not to touch anything, and a resumed
    /// turn must not be re-sent the whole conversation.
    #[must_use]
    pub fn prompts(&self) -> Vec<String> {
        self.seen.lock().expect("scripted provider lock").clone()
    }

    /// Structured images passed to each actual provider request.
    #[must_use]
    pub fn images(&self) -> Vec<Vec<crate::provider::ImageAttachment>> {
        self.images_seen
            .lock()
            .expect("scripted images lock")
            .clone()
    }

    /// Approval policies each attempt actually received.
    #[must_use]
    pub fn modes(&self) -> Vec<crate::provider::approval::ApprovalMode> {
        self.modes.lock().expect("scripted modes lock").clone()
    }

    /// Exact native model identifiers each attempt was asked to use.
    #[must_use]
    pub fn models(&self) -> Vec<Option<String>> {
        self.models.lock().expect("scripted models lock").clone()
    }

    /// Native sessions each attempt was asked to resume.
    #[must_use]
    pub fn resumes(&self) -> Vec<Option<String>> {
        self.resumes_seen
            .lock()
            .expect("scripted resumes lock")
            .clone()
    }

    /// Additional provider events to stream before each answer.
    pub fn narrate(&self, events: impl IntoIterator<Item = crate::agent::event::RunEvent>) {
        self.narration
            .lock()
            .expect("scripted narration lock")
            .extend(events);
    }
}

#[async_trait::async_trait]
impl crate::provider::AgentAdapter for ScriptedProvider {
    fn id(&self) -> crate::ProviderId {
        self.id
    }

    async fn status(&self) -> crate::ProviderStatus {
        crate::ProviderStatus {
            id: self.id,
            enabled: true,
            installed: true,
            version: Some(crate::provider::doctor::minimum_version(self.id).to_string()),
            quota: crate::provider::QuotaKnowledge::Unknown,
            cooldown_until: None,
            last_error: None,
        }
    }

    async fn execute(
        &self,
        request: crate::provider::RunRequest<'_>,
        events: Option<crate::provider::EventSink>,
    ) -> anyhow::Result<crate::AgentOutput> {
        self.seen
            .lock()
            .expect("scripted provider lock")
            .push(request.full_prompt());
        self.modes
            .lock()
            .expect("scripted modes lock")
            .push(request.approval);
        self.models
            .lock()
            .expect("scripted models lock")
            .push(request.model.map(str::to_owned));
        self.resumes_seen
            .lock()
            .expect("scripted resumes lock")
            .push(request.resume.map(str::to_owned));
        self.images_seen
            .lock()
            .expect("scripted images lock")
            .push(request.images.to_vec());
        // Narrate, because narration is what the transcript is made of. A real
        // adapter transcodes its CLI's stream into `RunEvent`s and the interface
        // draws those; `AgentOutput::events` is the other path, the one
        // `ducky run` prints. A stand-in that only filled in the return value
        // answered a turn that drew as empty.
        if let Some(events) = events {
            let narration = self
                .narration
                .lock()
                .expect("scripted narration lock")
                .clone();
            for event in narration {
                let pending = match &event {
                    crate::agent::event::RunEvent::InteractionRequested { request, .. } => {
                        Some(request.clone())
                    }
                    _ => None,
                };
                let _ = events.send(event);
                if let Some(pending) = pending {
                    let receiver = request.interactions.as_ref().expect("interactive fixture");
                    let response = receiver.lock().await.recv().await.expect("an answer");
                    anyhow::ensure!(response.id() == &pending.id, "answer to another question");
                }
            }
            if !self.takes.is_zero() {
                tokio::time::sleep(self.takes).await;
            }
            if let Some(reason) = self.failure.lock().expect("scripted failure lock").as_ref() {
                anyhow::bail!("{reason}");
            }
            let path = crate::agent::event::AgentPath::root();
            let _ = events.send(crate::agent::event::RunEvent::Text {
                path,
                chunk: self.answer.clone(),
            });
        }
        Ok(crate::AgentOutput {
            provider: self.id,
            events: vec![crate::AgentEvent::Text(self.answer.clone())],
            success: true,
            exit_code: Some(0),
        })
    }
}

/// A running interface, and the screen it is drawn on.
pub struct Harness<'a> {
    app: App<'a>,
    screen: TestScreen,
}

impl Harness<'_> {
    /// Exercise the production startup question against isolated fixture trust.
    pub fn require_workspace_trust(&mut self) {
        self.app.workspace_trust_required = true;
        self.app.check_workspace_trust();
        self.draw();
    }

    /// Start the session the way the binary does, worktrees included: the
    /// startup question first, and the session's checkout only once it is
    /// answered. The fixture directory has to be a real repository for a
    /// worktree to come of it — see [`Fixture::with_repository`].
    pub async fn start_session_with_worktree(&mut self) {
        self.app.workspace_trust_required = true;
        self.app.worktrees = true;
        self.app.workspace_ready = false;
        self.app.prepare_workspace().await;
        self.draw();
    }

    /// Leave, the way the event loop does on the way out: an unused checkout is
    /// let go of and the conversation is written down. Returns the id the
    /// binary would print as `ducky --resume <id>`, if there is one to print.
    pub async fn leave(&mut self) -> Option<String> {
        self.app.close().await.session_id
    }

    /// The directory the interface is working in right now — the session's
    /// worktree once one has been made, the fixture directory before that.
    #[must_use]
    pub fn current_directory(&self) -> &std::path::Path {
        &self.app.cwd
    }
    /// Simulate focus leaving while the terminal hides its caret independently.
    pub fn lose_window_focus(&mut self) {
        self.screen.hide_cursor_externally();
    }

    /// Deliver the same focus-return handler used by the idle event loop.
    pub fn regain_window_focus(&mut self) {
        self.app.focus_gained(&mut self.screen).unwrap();
    }

    pub fn cursor_visible(&self) -> bool {
        self.screen.cursor_visible()
    }

    pub fn focus_restores(&self) -> usize {
        self.screen.focus_restores
    }

    /// Deliver window focus return on a chosen tick while a provider runs.
    pub fn queue_focus_gained_after(&mut self, reads: usize) {
        self.screen
            .queue_event_after(reads, crossterm::event::Event::FocusGained);
    }

    /// Native CLI offers recorded without launching a provider or touching a TTY.
    pub fn native_handoffs(&self) -> &[(crate::ProviderId, String)] {
        &self.screen.native_handoffs
    }

    /// Simulate a native return while exercising production sync/render handling.
    pub fn queue_native_outcome(
        &mut self,
        outcome: anyhow::Result<crate::provider::handoff::SessionOutcome>,
    ) {
        self.screen.native_outcomes.push_back(outcome);
    }

    pub fn native_returns(&self) -> usize {
        self.screen.resumes
    }

    /// Clipboard requests recorded by this isolated interface; never the desktop clipboard.
    pub fn clipboard_offers(&self) -> &[String] {
        &self.app.clipboard_offers
    }

    /// Press a key, let the interface settle, and repaint.
    pub async fn key(&mut self, key: KeyEvent) {
        self.app
            .key(key, &mut self.screen)
            .await
            .expect("a key press must not fail the interface");
        self.settle().await;
        self.draw();
    }

    /// The work the event loop does around a keypress, which is not `App::key`
    /// and is not nothing.
    ///
    /// A message queued during a turn is not sent by the key that queued it —
    /// it is sent by the loop, on a later pass, once the provider is free. A
    /// harness that only called `App::key` modelled a keyboard attached to no
    /// program: the key was read, the message was queued, and it sat there.
    async fn settle(&mut self) {
        // Until the queue stops moving. The loop sends one per pass because each
        // send runs a whole turn; here the turns have already run by the time
        // `send_queued` returns, so this is the same drain with the waiting
        // taken out. Bounded so a queue that refills itself fails the test
        // rather than hanging it.
        for _ in 0..64 {
            let sent = self
                .app
                .send_queued(&mut self.screen)
                .await
                .expect("sending a queued message must not fail the interface");
            if !sent {
                return;
            }
        }
        panic!("the queued messages never stopped arriving");
    }

    /// Finish the same asynchronous provider-history scan as the event loop.
    pub async fn wait_for_history(&mut self) {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while self
                .app
                .history_scan
                .as_ref()
                .is_some_and(|scan| !scan.is_finished())
            {
                tokio::task::yield_now().await;
            }
            self.app.finish_history_scan().await;
        })
        .await
        .expect("temporary history scan must finish");
        self.draw();
    }

    /// Press an unmodified key.
    pub async fn press(&mut self, code: KeyCode) {
        self.key(KeyEvent::new(code, KeyModifiers::NONE)).await;
    }

    /// Press a key with modifiers held.
    pub async fn press_with(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        self.key(KeyEvent::new(code, modifiers)).await;
    }

    /// Click a terminal cell through the same mouse handler as the event loop.
    pub async fn click(&mut self, column: u16, row: u16) {
        self.mouse(
            crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column,
            row,
        )
        .await;
    }

    pub async fn mouse(&mut self, kind: crossterm::event::MouseEventKind, column: u16, row: u16) {
        let event = crossterm::event::MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        if let super::mouse::MouseAction::SubmitModel = self.app.mouse(event) {
            self.app
                .submit(&mut self.screen)
                .await
                .expect("mouse selection must not fail the interface");
        }
        self.settle().await;
        self.draw();
    }

    /// Deliver a mouse event on a chosen input tick of a running turn.
    pub fn queue_mouse_after(
        &mut self,
        reads: usize,
        kind: crossterm::event::MouseEventKind,
        column: u16,
        row: u16,
    ) {
        self.screen.queue_event_after(
            reads,
            crossterm::event::Event::Mouse(crossterm::event::MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }),
        );
    }

    /// Press the same key `times` times.
    pub async fn press_times(&mut self, code: KeyCode, times: usize) {
        for _ in 0..times {
            self.press(code).await;
        }
    }

    /// Type `text`, one character key at a time.
    ///
    /// A real keyboard, not a paste: the interface treats the two differently on
    /// purpose (see `ui/paste.rs`), and a test that means to paste should say
    /// [`paste`](Harness::paste).
    pub async fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            self.press(KeyCode::Char(character)).await;
        }
    }

    /// Leave a key on the keyboard for a turn in flight to find.
    ///
    /// [`press`](Harness::press) hands a key to `App::key`, which is the idle
    /// reader — and it does not return until any turn it starts has finished, so
    /// it cannot be used to press a key *during* one. This queues the key
    /// instead, and the running turn picks it up on its next 100ms tick, exactly
    /// as it picks up a real one. Queue before pressing Enter.
    pub fn queue_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        self.queue_key_after(0, code, modifiers);
    }

    /// Leave a key for a turn that is properly under way.
    ///
    /// The run loop's ticker fires immediately, so a key queued for the first
    /// read is read before the provider has been asked anything — fine for a
    /// key about the draft, wrong for one about the turn. `reads` of 1 puts the
    /// key on the tick after that, with the provider actually working.
    pub fn queue_key_after(&mut self, reads: usize, code: KeyCode, modifiers: KeyModifiers) {
        self.screen.queue_event_after(
            reads,
            crossterm::event::Event::Key(press_event(code, modifiers)),
        );
    }

    /// Arrange a local clipboard image without opening the machine's clipboard.
    pub fn clipboard_image(&mut self, width: usize, height: usize, rgba: Vec<u8>) {
        self.app.clipboard_paste = Some(super::clipboard::Paste::Image {
            width,
            height,
            rgba,
        });
    }

    /// Arrange local clipboard text without reading a desktop.
    pub fn clipboard_text(&mut self, text: impl Into<String>) {
        self.app.clipboard_paste = Some(super::clipboard::Paste::Text(text.into()));
    }

    /// Deliver `text` as a bracketed paste, the way a terminal reports one.
    pub fn paste(&mut self, text: impl Into<String>) {
        self.app.paste_event(text.into());
        self.draw();
    }

    /// Put prompts in the transcript, as though they had already been sent.
    ///
    /// This is what gives a test a prompt history to walk, and a conversation
    /// long enough to scroll.
    pub fn seed_prompts<I, S>(&mut self, prompts: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for prompt in prompts {
            self.app.entries.push(Entry::sent(prompt));
        }
        self.draw();
    }

    /// Repaint without pressing anything.
    pub fn draw(&mut self) {
        // Split the borrow: the closure holds `app`, the call holds `screen`.
        let Self { app, screen } = self;
        let _ = super::screen::Screen::render(screen, &mut |frame| app.draw(frame));
    }

    /// Every frame painted, including those while a provider was running.
    #[must_use]
    pub fn frames(&self) -> &[String] {
        &self.screen.frames
    }

    /// The last painted frame, as lines with the styling dropped.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        self.screen.lines()
    }

    /// The last painted frame as one string, for a `contains` assertion.
    #[must_use]
    pub fn text(&self) -> String {
        self.screen.text()
    }

    /// The screen, for the suspend and resume counts.
    #[must_use]
    pub fn screen(&self) -> &TestScreen {
        &self.screen
    }

    /// Whether the interface has been asked to exit.
    #[must_use]
    pub fn quit_requested(&self) -> bool {
        self.app.quit
    }

    /// What is in the composer right now.
    ///
    /// The composer is one line of the frame among many, so reading it out of
    /// the rendered text is fiddly and brittle in a way that teaches nothing.
    /// Everything a test asserts *about the interface* should go through
    /// [`text`](Harness::text); this is for saying what was typed.
    #[must_use]
    pub fn composer(&self) -> &str {
        &self.app.input
    }
}

/// A `Press` event, which is the only kind the interface acts on.
#[must_use]
pub fn press_event(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    let mut key = KeyEvent::new(code, modifiers);
    key.kind = KeyEventKind::Press;
    key
}
