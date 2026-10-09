//! Transient one-line reports, shown over the transcript and then gone.
//!
//! The channel Ducky did not have. Without one, every action either says nothing
//! or spends a status card — a permanent entry in the conversation — to report
//! "copied". A transcript is a record of the work; "3 queued" is not part of the
//! work, and a reader scrolling back through it a week later should not have to
//! step over it.
//!
//! The rule this draws: **a toast is for what would otherwise go unsaid; a card
//! is for what needs reading.** Anything carrying an error, a caveat, or an
//! instruction stays a card, because a message that vanishes after four seconds
//! is a message the user may never have seen at all.

use super::*;

/// How long a toast stays up. Long enough to read a short line, short enough
/// that it is gone before it is in the way.
const LIFETIME: Duration = Duration::from_secs(4);

/// How many can stack before the oldest is pushed off. More than this and they
/// stop being glanceable, which is the only thing they are for.
const STACK: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ToastLevel {
    Info,
    Success,
    Warning,
}

impl ToastLevel {
    fn glyph(self) -> &'static str {
        match self {
            Self::Info => "·",
            Self::Success => "✓",
            Self::Warning => "!",
        }
    }

    fn color(self) -> Color {
        match self {
            Self::Info => theme().info,
            Self::Success => theme().success,
            Self::Warning => theme().warning,
        }
    }
}

pub(super) struct Toast {
    text: String,
    level: ToastLevel,
    raised_at: Instant,
}

impl Toast {
    fn expired(&self) -> bool {
        self.raised_at.elapsed() >= LIFETIME
    }
}

impl<'a> App<'a> {
    /// Say something small, once.
    pub(super) fn toast(&mut self, level: ToastLevel, text: impl Into<String>) {
        self.toasts.push(Toast {
            text: text.into(),
            level,
            raised_at: Instant::now(),
        });
        if self.toasts.len() > STACK {
            self.toasts.remove(0);
        }
    }

    /// Drop the toasts whose time is up, and say whether any went.
    ///
    /// The idle loop only redraws when something has happened, and a toast
    /// expiring is something happening that nobody pressed a key for. Without
    /// this the last toast of a session sits on screen until the user touches
    /// the keyboard again.
    pub(super) fn expire_toasts(&mut self) -> bool {
        let before = self.toasts.len();
        self.toasts.retain(|toast| !toast.expired());
        before != self.toasts.len()
    }

    /// The ones still worth drawing. Filtered rather than pruned, because
    /// drawing takes `&self` — and because a frame drawn from a stale list would
    /// show a toast that has already expired.
    fn visible_toasts(&self) -> Vec<&Toast> {
        self.toasts
            .iter()
            .filter(|toast| !toast.expired())
            .collect()
    }

    /// Stacked at the bottom-right of the transcript: nearest the composer,
    /// which is where the user is already looking, and out of the way of the
    /// prose they are reading on the left.
    pub(super) fn draw_toasts(&self, frame: &mut Frame, area: Rect) {
        let toasts = self.visible_toasts();
        if toasts.is_empty() {
            return;
        }
        let longest = toasts
            .iter()
            .map(|toast| toast.text.chars().count())
            .max()
            .unwrap_or(0);
        // Four for the borders and the glyph, plus a column of air each side.
        let width = (longest as u16).saturating_add(6);
        let width = width.min(area.width.saturating_sub(2));
        let height = toasts.len() as u16 + 2;
        // A terminal too small for the toast keeps its transcript instead: this
        // is the least important thing on the screen.
        if area.height < height || width < 10 {
            return;
        }
        let rect = Rect {
            x: area.right().saturating_sub(width + 1),
            y: area.bottom().saturating_sub(height),
            width,
            height,
        };
        let lines = toasts
            .iter()
            .map(|toast| {
                Line::from(vec![
                    Span::styled(
                        format!("{} ", toast.level.glyph()),
                        Style::default()
                            .fg(toast.level.color())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        compact_title(&toast.text, longest),
                        Style::default().fg(theme().text),
                    ),
                ])
            })
            .collect::<Vec<_>>();
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(lines).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(theme().border))
                    .style(Style::default().bg(theme().background_element))
                    .padding(Padding::horizontal(1)),
            ),
            rect,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn app_fixture() -> (tempfile::TempDir, Orchestrator) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open_at(temp.path().join("test.db")).unwrap();
        let orchestrator = Orchestrator::with_store(crate::Config::default(), true, store);
        (temp, orchestrator)
    }

    #[test]
    fn a_toast_is_dropped_once_its_time_is_up() {
        let (_temp, orchestrator) = app_fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));

        app.toast(ToastLevel::Success, "sent");
        assert!(!app.expire_toasts(), "nothing to drop yet");
        assert_eq!(app.visible_toasts().len(), 1);

        app.toasts[0].raised_at = Instant::now() - LIFETIME;
        assert_eq!(
            app.visible_toasts().len(),
            0,
            "an expired toast is not drawn"
        );
        assert!(
            app.expire_toasts(),
            "and the loop is told, so the screen it left is repainted"
        );
        assert!(app.toasts.is_empty());
    }

    /// A stack taller than this stops being something you can glance at, which
    /// is the only thing a toast is for.
    #[test]
    fn the_stack_pushes_the_oldest_off() {
        let (_temp, orchestrator) = app_fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        for index in 0..STACK + 2 {
            app.toast(ToastLevel::Info, format!("{index}"));
        }
        assert_eq!(app.toasts.len(), STACK);
        assert_eq!(app.toasts[0].text, "2", "the oldest two went");
    }
}
