//! The terminal, behind a trait, so the keyboard can be driven without one.
//!
//! `App::key` arbitrates between every subsystem Ducky has: the completion list,
//! the history walk, the multi-line draft, the transcript scroll, and the five
//! modals that each claim the whole keyboard while they are open. That
//! arbitration is where a key ends up meaning two things at once — Up walking
//! history *and* owing the transcript a scroll was exactly that bug — and it was
//! the one part of the interface no test could reach, because `key` took a
//! `DefaultTerminal` and a `DefaultTerminal` needs a real terminal.
//!
//! So the terminal is a trait now. Production passes the real one; a test passes
//! [`TestScreen`], which draws into an in-memory buffer it can then read back.
//!
//! The trait is deliberately narrow, because this is all the interface ever
//! asked a terminal for:
//!
//! * [`Screen::render`] — every frame, from six call sites;
//! * [`Screen::focus_gained`] — repaint the current input owner's caret when
//!   the terminal window receives focus again;
//! * [`Screen::suspend`] / [`Screen::resume`] — the two moments Ducky hands the
//!   screen to another full-screen program (`$EDITOR`, a provider's own CLI) and
//!   takes it back;
//! * [`Screen::drain_events`] — the keyboard, for the one reader that cannot
//!   block on it: a turn in flight, checking on a tick whether the user has
//!   asked it to stop.
//!
//! The idle reader in [`App::run`](super::App::run) still calls crossterm
//! directly, and should: it *waits* for a key, and a harness that replaces the
//! whole loop has nothing to wait on. The seam is for the reader that runs
//! inside a turn, which a test does reach.
//!
//! `Terminal::backend` is not here. It is only ever read by tests, and a test
//! holding a [`TestScreen`] reads the buffer through [`TestScreen::lines`]
//! instead.

use crossterm::event::Event;
use ratatui::{DefaultTerminal, Frame};

/// What the interface needs a terminal to do.
///
/// Object-safe on purpose: `App` holds a `&mut dyn Screen` rather than a type
/// parameter, so that adding the seam did not make `App<'a>` into
/// `App<'a, S: Screen>` and rewrite every signature in `ui/` that mentions it.
pub(crate) trait Screen {
    /// Paint one frame. The closure is `&mut dyn FnMut` rather than `FnOnce`
    /// because a trait object cannot take an unsized `FnOnce` by value.
    fn render(&mut self, draw: &mut dyn FnMut(&mut Frame)) -> std::io::Result<()>;

    /// Reassert the frame's cursor after returning to the terminal window.
    /// Drawing explicitly shows or hides it according to the current input owner.
    fn focus_gained(&mut self, draw: &mut dyn FnMut(&mut Frame)) -> std::io::Result<()> {
        self.render(draw)
    }

    /// Give the screen back to the shell, before another full-screen program
    /// takes stdin.
    fn suspend(&mut self);

    /// A test screen records native launches without opening a process or TTY.
    /// Real screens return false, leaving the native PTY in charge of I/O.
    fn capture_native_handoff(&mut self, _provider: crate::ProviderId, _native_id: &str) -> bool {
        false
    }

    /// Optional simulated outcome, exercising the same return handling as a PTY.
    fn native_handoff_outcome(
        &mut self,
    ) -> Option<anyhow::Result<crate::provider::handoff::SessionOutcome>> {
        None
    }

    /// Discard terminal events left by a native program before painting Ducky.
    /// In-memory screens have no foreign terminal events to consume.
    fn discard_native_events(&mut self) {}

    /// Every input event waiting right now, without blocking.
    ///
    /// The keyboard is part of the terminal, and it needs a seam for the same
    /// reason the screen did. A turn in flight re-reads the keyboard on a 100ms
    /// tick — that is how Esc is heard — and read it straight from crossterm,
    /// which in a test means reading the process's own stdin. That did not fail
    /// cleanly: a turn that finished inside 100ms never reached the poll and
    /// passed, and a slower one hit `Failed to initialize input reader`. The
    /// same test did both depending on the machine.
    fn drain_events(&mut self) -> std::io::Result<Vec<Event>>;

    /// Take the screen back from whatever had it, and paint `draw` as the first
    /// frame of the interface returning.
    ///
    /// Taking the closure rather than leaving the caller to `render` afterwards
    /// keeps the whole take-back atomic: the escape codes that hold the
    /// terminal still while Ducky reasserts raw mode have to bracket the repaint
    /// itself, and knowing that is the terminal's job rather than the caller's.
    fn resume(&mut self, draw: &mut dyn FnMut(&mut Frame));
}

impl Screen for DefaultTerminal {
    fn render(&mut self, draw: &mut dyn FnMut(&mut Frame)) -> std::io::Result<()> {
        super::logo::prepare();
        self.draw(|frame| draw(frame))?;
        Ok(())
    }

    fn suspend(&mut self) {
        super::logo::invalidate();
        super::mouse::disable();
        ratatui::restore();
    }

    fn discard_native_events(&mut self) {
        for _ in 0..8 {
            if !crossterm::event::poll(std::time::Duration::ZERO).unwrap_or(false) {
                break;
            }
            let _ = crossterm::event::read();
        }
    }

    fn drain_events(&mut self) -> std::io::Result<Vec<Event>> {
        let mut events = Vec::new();
        while crossterm::event::poll(std::time::Duration::ZERO)? {
            events.push(crossterm::event::read()?);
        }
        Ok(events)
    }

    fn resume(&mut self, draw: &mut dyn FnMut(&mut Frame)) {
        // Never leave the alternate screen here: doing so exposes the shell for
        // a frame. Hold terminal rendering while Ducky reasserts raw/alternate
        // mode and paints its complete replacement frame.
        let mut stdout = std::io::stdout();
        let _ = crossterm::execute!(stdout, crossterm::terminal::BeginSynchronizedUpdate);
        *self = ratatui::init();
        // The program that had this terminal in between left it however it
        // liked, and `ratatui::init` does not ask for bracketed paste.
        super::paste::enable_bracketed_paste();
        super::mouse::enable();
        super::logo::prepare();
        let _ = self.draw(|frame| draw(frame));
        let _ = crossterm::execute!(stdout, crossterm::terminal::EndSynchronizedUpdate);
    }
}

/// A screen that draws into memory, for a test that drives the real keyboard.
///
/// [`suspend`](Screen::suspend) and [`resume`](Screen::resume) are recorded
/// rather than performed: a test must never put the process that is running it
/// into raw mode, and a test that presses `Ctrl+X` still wants to assert that
/// Ducky *offered* the screen to `$EDITOR`.
#[cfg(any(test, feature = "harness"))]
pub struct TestScreen {
    terminal: ratatui::Terminal<ratatui::backend::TestBackend>,
    /// How many times the screen was handed to another program and taken back.
    pub suspends: usize,
    pub resumes: usize,
    pub focus_restores: usize,
    pub native_handoffs: Vec<(crate::ProviderId, String)>,
    pub native_outcomes:
        std::collections::VecDeque<anyhow::Result<crate::provider::handoff::SessionOutcome>>,
    /// Painted frames, including those produced inside a running turn.
    pub frames: Vec<String>,
    /// Input a test has queued for a turn in flight to pick up, each with the
    /// number of reads it still has to sit out first.
    pending: Vec<(usize, Event)>,
}

#[cfg(any(test, feature = "harness"))]
impl TestScreen {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            terminal: ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                .expect("a TestBackend cannot fail to initialise"),
            suspends: 0,
            resumes: 0,
            focus_restores: 0,
            native_handoffs: Vec::new(),
            native_outcomes: std::collections::VecDeque::new(),
            frames: Vec::new(),
            pending: Vec::new(),
        }
    }

    /// Queue an event for the next time the interface reads the keyboard.
    ///
    /// Keys pressed at an idle interface go straight to `App::key`. This is for
    /// the other case: a key pressed while a turn is *running*, which the turn
    /// picks up on its own tick — the Esc that cancels, and the Ctrl+C that
    /// interrupts.
    pub fn queue_event(&mut self, event: Event) {
        self.queue_event_after(0, event);
    }

    /// Queue an event that sits out the next `reads` reads of the keyboard.
    ///
    /// A run loop's ticker fires its first tick straight away, before the
    /// provider has been asked anything — so a key queued for the first read
    /// reaches a turn that has been started but not yet begun. `reads` of 1 is
    /// how a test reaches a turn that is genuinely in flight.
    pub fn queue_event_after(&mut self, reads: usize, event: Event) {
        self.pending.push((reads, event));
    }

    /// Simulate a terminal-side cursor change without updating Ratatui's state.
    pub fn hide_cursor_externally(&mut self) {
        use ratatui::backend::Backend;
        self.terminal.backend_mut().hide_cursor().unwrap();
    }

    pub fn cursor_visible(&self) -> bool {
        self.terminal.backend().cursor_visible()
    }

    /// The last painted frame, as the plain lines it would put on screen with
    /// the styling dropped and the trailing blanks trimmed.
    ///
    /// This is what an assertion reads. Comparing rendered text rather than
    /// internal state is the whole point: a test that asserts
    /// `app.scroll == Manual { .. }` passes on an interface that never actually
    /// moved the transcript.
    /// The painted cells, including colors, for visual regression assertions.
    pub fn buffer(&self) -> &ratatui::buffer::Buffer {
        self.terminal.backend().buffer()
    }

    pub fn lines(&self) -> Vec<String> {
        let buffer = self.terminal.backend().buffer();
        buffer
            .content
            .chunks(buffer.area.width as usize)
            .map(|row| {
                row.iter()
                    .map(ratatui::buffer::Cell::symbol)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    /// The last painted frame as one string, for `contains` assertions.
    pub fn text(&self) -> String {
        self.lines().join("\n")
    }
}

#[cfg(any(test, feature = "harness"))]
impl Screen for TestScreen {
    fn focus_gained(&mut self, draw: &mut dyn FnMut(&mut Frame)) -> std::io::Result<()> {
        self.focus_restores += 1;
        self.render(draw)
    }

    fn capture_native_handoff(&mut self, provider: crate::ProviderId, native_id: &str) -> bool {
        self.native_handoffs.push((provider, native_id.to_owned()));
        true
    }
    fn native_handoff_outcome(
        &mut self,
    ) -> Option<anyhow::Result<crate::provider::handoff::SessionOutcome>> {
        self.native_outcomes.pop_front()
    }
    fn render(&mut self, draw: &mut dyn FnMut(&mut Frame)) -> std::io::Result<()> {
        // `TestBackend`'s error type is `Infallible`: painting into memory
        // cannot fail, so there is nothing here to convert into an `io::Error`.
        let Ok(()) = self.terminal.draw(|frame| draw(frame)).map(|_| ());
        self.frames.push(self.text());
        Ok(())
    }

    fn suspend(&mut self) {
        self.suspends += 1;
    }

    fn drain_events(&mut self) -> std::io::Result<Vec<Event>> {
        let mut ready = Vec::new();
        self.pending
            .retain_mut(|(reads, event)| match reads.checked_sub(1) {
                Some(left) => {
                    *reads = left;
                    true
                }
                None => {
                    ready.push(event.clone());
                    false
                }
            });
        Ok(ready)
    }

    fn resume(&mut self, draw: &mut dyn FnMut(&mut Frame)) {
        self.resumes += 1;
        // Still paints: a test that pressed Ctrl+X wants to assert the frame
        // that came back holds the edited draft.
        let _ = self.terminal.draw(|frame| draw(frame));
    }
}
