//! Mouse ownership and hit testing against the completion list actually drawn.

use super::*;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, MouseButton, MouseEvent, MouseEventKind,
};

pub(super) fn enable() {
    let _ = crossterm::execute!(std::io::stdout(), EnableMouseCapture);
}

pub(super) fn disable() {
    let _ = crossterm::execute!(std::io::stdout(), DisableMouseCapture);
}

/// Owns capture until normal exit, an error, or unwinding the interface.
pub(super) struct Capture;

impl Capture {
    pub(super) fn new() -> Self {
        enable();
        Self
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        disable();
    }
}

pub(super) struct CompletionPopup {
    pub area: Rect,
    pub offset: usize,
    pub draft: String,
}

pub(super) enum MouseAction {
    Ignore,
    Redraw,
    SubmitModel,
}

impl App<'_> {
    pub(super) fn mouse(&mut self, event: MouseEvent) -> MouseAction {
        // A hidden draft must never receive a click through the owning surface.
        if self.interaction_dialog.is_some()
            || self.trust_dialog.is_some()
            || self.workspace_dialog.is_some()
            || self.resume_picker.is_some()
            || self.panel.is_some()
            || self.diff.is_some()
            || self.composer_focus == ComposerFocus::Queued
        {
            return MouseAction::Ignore;
        }
        let completions = self.completions();
        let inside = self
            .completion_popup
            .borrow()
            .as_ref()
            .filter(|popup| {
                popup.draft == self.input && popup.area.contains((event.column, event.row).into())
            })
            .map(|popup| (popup.area, popup.offset));
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let Some((area, offset)) = inside else {
                    return MouseAction::Ignore;
                };
                let inner = area.inner(Margin::new(1, 1));
                if !inner.contains((event.column, event.row).into()) {
                    return MouseAction::Ignore;
                }
                let index = offset + usize::from(event.row - inner.y);
                let Some(item) = completions.items.get(index) else {
                    return MouseAction::Ignore;
                };
                let model =
                    completions.kind == Completing::Commands && item.value.starts_with("/model ");
                return self.click_completion(index, model);
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if inside.is_some() => {
                self.completion_navigated = Some(self.input.clone());
                if event.kind == MouseEventKind::ScrollUp {
                    self.completion = self.completion.saturating_sub(1);
                } else {
                    self.completion =
                        (self.completion + 1).min(completions.len().saturating_sub(1));
                }
            }
            MouseEventKind::ScrollUp => self.scroll_by_hand(self.scroll_up(3)),
            MouseEventKind::ScrollDown => self.scroll_by_hand(self.scroll_down(3)),
            _ => return MouseAction::Ignore,
        }
        MouseAction::Redraw
    }

    fn click_completion(&mut self, index: usize, model: bool) -> MouseAction {
        self.completion = index;
        self.composer_focus = ComposerFocus::Input;
        self.apply_completion(&self.completions());
        if model {
            MouseAction::SubmitModel
        } else {
            MouseAction::Redraw
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::screen::TestScreen;
    use super::*;
    use crate::{Config, Orchestrator, store::Store};

    #[test]
    fn a_panel_owns_clicks_even_before_the_next_frame_clears_popup_geometry() {
        let temp = tempfile::tempdir().unwrap();
        let orchestrator = Orchestrator::with_store(
            Config::default(),
            true,
            Store::open_at(temp.path().join("store.db")).unwrap(),
        )
        .with_usage_database(temp.path().join("usage.db"))
        .without_native_usage();
        let mut app = App::new(&orchestrator, temp.path().to_path_buf());
        let mut screen = TestScreen::new(100, 40);
        app.input = "/model sonnet".into();
        app.cursor = app.input.chars().count();
        screen.render(&mut |frame| app.draw(frame)).unwrap();
        let popup = app.completion_popup.borrow().as_ref().unwrap().area;
        app.open_panel(Tab::Status);
        let action = app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: popup.x + 3,
            row: popup.y + 1,
            modifiers: KeyModifiers::NONE,
        });
        assert!(matches!(action, MouseAction::Ignore));
        assert_eq!(app.input, "/model sonnet");
        screen.render(&mut |frame| app.draw(frame)).unwrap();
        assert!(screen.text().contains("Status"), "{}", screen.text());
        assert!(!screen.text().contains("/model claude/sonnet"));
    }

    #[test]
    fn a_resize_invalidates_mouse_targets_until_the_popup_is_redrawn() {
        let temp = tempfile::tempdir().unwrap();
        let orchestrator = Orchestrator::with_store(
            Config::default(),
            true,
            Store::open_at(temp.path().join("store.db")).unwrap(),
        )
        .with_usage_database(temp.path().join("usage.db"))
        .without_native_usage();
        let mut app = App::new(&orchestrator, temp.path().to_path_buf());
        let mut screen = TestScreen::new(100, 40);
        app.input = "/model sonnet".into();
        app.cursor = app.input.chars().count();
        screen.render(&mut |frame| app.draw(frame)).unwrap();
        let popup = app.completion_popup.borrow().as_ref().unwrap().area;
        app.resize((20, 5));
        let action = app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: popup.x + 3,
            row: popup.y + 1,
            modifiers: KeyModifiers::NONE,
        });
        assert!(matches!(action, MouseAction::Ignore));
        let mut narrow = TestScreen::new(20, 5);
        narrow.render(&mut |frame| app.draw(frame)).unwrap();
        assert!(!narrow.text().contains("/model claude/sonnet"));
        let action = app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 3,
            row: 1,
            modifiers: KeyModifiers::NONE,
        });
        assert!(matches!(action, MouseAction::Ignore));
        assert_eq!(app.input, "/model sonnet");
    }
}
