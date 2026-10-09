//! Mouse ownership and hit testing against the completion list actually drawn.

use super::*;
use crossterm::event::{
    DisableFocusChange, DisableMouseCapture, EnableFocusChange, EnableMouseCapture, MouseButton,
    MouseEvent, MouseEventKind,
};

pub(super) fn enable() {
    let _ = capture_modes(&mut std::io::stdout(), true);
}

pub(super) fn disable() {
    let _ = capture_modes(&mut std::io::stdout(), false);
}

// Focus reporting shares the mouse lifecycle: startup, suspend, resume and exit.
// Keep the writer injectable so lifecycle escape sequences need no real terminal.
fn capture_modes(writer: &mut impl std::io::Write, enabled: bool) -> std::io::Result<()> {
    if enabled {
        crossterm::execute!(writer, EnableMouseCapture, EnableFocusChange)
    } else {
        crossterm::execute!(writer, DisableFocusChange, DisableMouseCapture)
    }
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

#[derive(Clone)]
pub(super) struct TranscriptView {
    area: Rect,
    rows: Vec<Vec<ratatui::buffer::Cell>>,
}

pub(super) struct TextSelection {
    view: TranscriptView,
    anchor: (u16, u16),
    end: (u16, u16),
}

impl TextSelection {
    fn bounds(&self) -> ((u16, u16), (u16, u16)) {
        let (a, b) = (self.anchor, self.end);
        if (a.1, a.0) <= (b.1, b.0) {
            (a, b)
        } else {
            (b, a)
        }
    }

    fn text(&self) -> String {
        if self.anchor == self.end {
            return String::new();
        }
        let ((sx, sy), (ex, ey)) = self.bounds();
        (sy..=ey)
            .map(|y| {
                let start = if y == sy { sx } else { self.view.area.x };
                let end = if y == ey {
                    ex
                } else {
                    self.view.area.right().saturating_sub(1)
                };
                let cells = &self.view.rows[usize::from(y - self.view.area.y)];
                let mut result = String::new();
                let mut skip = 0;
                for (x, cell) in cells.iter().enumerate() {
                    let symbol = cell.symbol();
                    if skip > 0 {
                        skip -= 1;
                        continue;
                    }
                    skip = Span::raw(symbol).width().saturating_sub(1);
                    let column = self.view.area.x + x as u16;
                    if column + skip as u16 >= start && column <= end {
                        result.push_str(symbol);
                    }
                }
                result.trim_end().to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub(super) enum MouseAction {
    Ignore,
    Redraw,
    SubmitModel,
}

impl App<'_> {
    pub(super) fn copy_selected_text(&mut self) -> bool {
        if self.panel.is_some()
            || self.diff.is_some()
            || self.interaction_dialog.is_some()
            || self.trust_dialog.is_some()
            || self.workspace_dialog.is_some()
            || self.resume_picker.is_some()
            || self.composer_focus == ComposerFocus::Queued
        {
            return false;
        }
        let Some(text) = self
            .transcript_selection
            .borrow()
            .as_ref()
            .map(TextSelection::text)
            .filter(|text| !text.trim().is_empty())
        else {
            return false;
        };
        self.copy_text(&text, "selection");
        true
    }

    pub(super) fn draw_text_selection(&self, frame: &mut Frame, area: Rect) {
        let rows = (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| frame.buffer_mut()[(x, y)].clone())
                    .collect()
            })
            .collect();
        let view = TranscriptView { area, rows };
        let mut selected = self.transcript_selection.borrow_mut();
        if selected.as_ref().is_some_and(|selection| {
            let ((_, sy), (_, ey)) = selection.bounds();
            selection.view.area.x != area.x
                || selection.view.area.y != area.y
                || selection.view.area.width != area.width
                || ey >= area.bottom()
                || (sy..=ey).any(|y| {
                    selection.view.rows[usize::from(y - selection.view.area.y)]
                        != view.rows[usize::from(y - area.y)]
                })
        }) {
            *selected = None;
        }
        *self.transcript_view.borrow_mut() = Some(view);
        let Some(selection) = selected.as_ref() else {
            return;
        };
        if selection.anchor == selection.end {
            return;
        }
        let ((sx, sy), (ex, ey)) = selection.bounds();
        for y in sy..=ey {
            let start = if y == sy { sx } else { area.x };
            let end = if y == ey {
                ex
            } else {
                area.right().saturating_sub(1)
            };
            let mut skip = 0;
            for (index, cell) in selection.view.rows[usize::from(y - area.y)]
                .iter()
                .enumerate()
            {
                let symbol = cell.symbol();
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                skip = Span::raw(symbol).width().saturating_sub(1);
                let x = area.x + index as u16;
                let last = (x + skip as u16).min(area.right().saturating_sub(1));
                if x <= end && last >= start {
                    for column in x..=last {
                        frame.buffer_mut()[(column, y)]
                            .set_bg(theme().primary)
                            .set_fg(theme().selected_text);
                    }
                }
            }
        }
    }

    pub(super) fn dismiss_text_selection(&self, key: KeyEvent) -> bool {
        key.code == KeyCode::Esc && self.transcript_selection.borrow_mut().take().is_some()
    }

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
                    let deselected = self.transcript_selection.borrow_mut().take().is_some();
                    let view = self
                        .transcript_view
                        .borrow()
                        .as_ref()
                        .filter(|view| view.area.contains((event.column, event.row).into()))
                        .cloned();
                    if let Some(view) = view {
                        let manual = {
                            let measured = self.measured.borrow();
                            measured.anchor(measured.offset(self.scroll))
                        };
                        self.scroll_by_hand(manual);
                        *self.transcript_selection.borrow_mut() = Some(TextSelection {
                            view,
                            anchor: (event.column, event.row),
                            end: (event.column, event.row),
                        });
                        return MouseAction::Redraw;
                    }
                    return if deselected {
                        MouseAction::Redraw
                    } else {
                        MouseAction::Ignore
                    };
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
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left) => {
                let mut selection = self.transcript_selection.borrow_mut();
                let Some(selection) = selection.as_mut() else {
                    return MouseAction::Ignore;
                };
                let area = selection.view.area;
                selection.end = (
                    event.column.clamp(area.x, area.right().saturating_sub(1)),
                    event.row.clamp(area.y, area.bottom().saturating_sub(1)),
                );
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
            MouseEventKind::ScrollUp => {
                self.transcript_selection.borrow_mut().take();
                self.scroll_by_hand(self.scroll_up(3));
            }
            MouseEventKind::ScrollDown => {
                self.transcript_selection.borrow_mut().take();
                self.scroll_by_hand(self.scroll_down(3));
            }
            _ => return MouseAction::Ignore,
        }
        MouseAction::Redraw
    }

    fn click_completion(&mut self, index: usize, model: bool) -> MouseAction {
        self.transcript_selection.borrow_mut().take();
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
    fn focus_reporting_follows_mouse_capture_in_both_directions() {
        let mut enabled = Vec::new();
        capture_modes(&mut enabled, true).unwrap();
        let enabled = String::from_utf8(enabled).unwrap();
        assert!(enabled.contains("\x1b[?1004h"));
        assert!(enabled.contains("\x1b[?1000h"));

        let mut disabled = Vec::new();
        capture_modes(&mut disabled, false).unwrap();
        let disabled = String::from_utf8(disabled).unwrap();
        assert!(disabled.contains("\x1b[?1004l"));
        assert!(disabled.contains("\x1b[?1000l"));
    }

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
        assert!(
            !matches!(action, MouseAction::SubmitModel),
            "the transcript click must not submit a stale model"
        );
        assert_eq!(app.input, "/model sonnet");
    }
}
