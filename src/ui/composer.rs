//! The prompt line the user types into, and the status rows beneath it.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ComposerFocus {
    Input,
    Sessions,
}

pub(super) fn char_byte(value: &str, index: usize) -> usize {
    value
        .char_indices()
        .nth(index)
        .map(|(i, _)| i)
        .unwrap_or(value.len())
}
/// Transcript rows kept visible before the completion popup may claim space.
pub(super) const MINIMUM_TRANSCRIPT_HEIGHT: u16 = 3;
/// Wrapped input rows the composer grows to before it scrolls internally.
pub(super) const COMPOSER_MAXIMUM_ROWS: usize = 5;

/// Columns available for text inside the bordered, padded composer.
pub(super) fn composer_columns(width: u16) -> u16 {
    width.saturating_sub(4).max(1)
}

/// Height of the bordered composer: two border rows plus the wrapped input, so a
/// long prompt grows the box instead of scrolling it sideways. It stops growing
/// before it can crowd out the transcript.
pub(super) fn composer_height(characters: usize, width: u16) -> u16 {
    let columns = usize::from(composer_columns(width));
    let rows = (characters + 1).div_ceil(columns);
    rows.clamp(1, COMPOSER_MAXIMUM_ROWS) as u16 + 2
}

/// Example prompts ghosted in the composer when it is empty, so a new user
/// sees how to phrase a request instead of a bare "message" label.
const COMPOSER_HINTS: &[&str] = &[
    "Try \"edit src/main.rs to add error handling\"",
    "Try \"explain how this file works\"",
    "Try \"fix the failing test\"",
    "Try \"add tests for the auth module\"",
    "Try \"review my latest changes\"",
    "Type / for commands",
];

/// Picked once per run, from the wall clock, so it holds still across frames
/// instead of reshuffling as the user types and deletes.
pub(super) fn random_hint() -> &'static str {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or(0);
    COMPOSER_HINTS[nanos as usize % COMPOSER_HINTS.len()]
}

/// Hard character wrap. Word wrapping would put the caret in a different place
/// than the text it belongs to.
pub(super) fn wrap_columns(value: &str, columns: u16) -> Vec<String> {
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
impl<'a> App<'a> {
    pub(super) fn selection_label(&self) -> String {
        match &self.conversation.selection {
            SelectionMode::Auto { tier } => format!("Auto · {tier}"),
            SelectionMode::Provider { provider, tier } => format!("{provider} · {tier}"),
            SelectionMode::Model { provider, model_id } => format!(
                "{provider} · {}",
                crate::provider::catalog::display_model_name(*provider, model_id)
            ),
        }
    }
    pub(super) fn footer_provider(&self) -> Option<ProviderId> {
        self.active_run
            .as_ref()
            .and_then(|run| match run.phase {
                RunPhase::Routing => None,
                RunPhase::Working { provider, .. } => Some(provider),
            })
            .or_else(|| self.conversation.selection.provider())
            .or(self.active_provider)
    }
    pub(super) fn footer_model(&self) -> String {
        if let Some(run) = &self.active_run {
            return match &run.phase {
                RunPhase::Routing => "model pending".into(),
                RunPhase::Working { model, .. } => model.clone(),
            };
        }
        match &self.conversation.selection {
            SelectionMode::Model { provider, model_id } => {
                crate::provider::catalog::display_model_name(*provider, model_id)
            }
            _ => self
                .active_model
                .as_ref()
                .map(|model| model.display_name.clone())
                .unwrap_or_else(|| "model pending".into()),
        }
    }
    /// Shift+Tab: step to the next approval mode. A provider already running was
    /// launched under the old mode and its command line cannot be rewritten, but
    /// one with an interactive transport still routes each tool call back to
    /// Ducky — so raising the mode to auto-approve takes effect on the running
    /// turn too (see [`super::interaction::auto_response`]), not only the next.
    pub(super) fn cycle_approval(&mut self) {
        self.conversation.approval = self.conversation.approval.next();
        self.status = format!("approval: {}", self.conversation.approval.label());
    }

    /// The colour of the mode badge: louder the more the turn may do unasked.
    pub(super) fn approval_style(&self) -> Style {
        let colour = match self.conversation.approval {
            ApprovalMode::Ask => Color::DarkGray,
            ApprovalMode::Plan => Color::Cyan,
            ApprovalMode::AcceptEdits => Color::Yellow,
            ApprovalMode::AutoApprove => Color::Red,
        };
        Style::default().fg(colour).add_modifier(Modifier::BOLD)
    }

    pub(super) fn effort_label(&self) -> String {
        self.conversation
            .selection
            .tier()
            .map(|tier| tier.to_string())
            .unwrap_or_else(|| "Direct".into())
    }
    pub(super) fn quota_left_label(&self, provider: Option<ProviderId>) -> String {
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
    pub(super) fn footer_text(&self) -> Text<'static> {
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
    pub(super) fn insert(&mut self, ch: char) {
        let byte = char_byte(&self.input, self.cursor);
        self.input.insert(byte, ch);
        self.cursor += 1;
        self.completion = 0
    }
    pub(super) fn backspace(&mut self) {
        if self.cursor > 0 {
            let a = char_byte(&self.input, self.cursor - 1);
            let b = char_byte(&self.input, self.cursor);
            self.input.replace_range(a..b, "");
            self.cursor -= 1
        }
    }
    pub(super) fn delete(&mut self) {
        if self.cursor < self.input.chars().count() {
            let a = char_byte(&self.input, self.cursor);
            let b = char_byte(&self.input, self.cursor + 1);
            self.input.replace_range(a..b, "");
        }
    }

    pub(super) fn draw_chat(&self, frame: &mut Frame) {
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
        // Messages queued mid-turn sit just above the composer so the user can
        // see what is waiting to go out. At most three lines; a longer queue
        // collapses its tail into a count.
        let queued_height = if self.queued.is_empty() {
            0
        } else {
            (self.queued.len().min(3)) as u16
        };
        let [body, popup, queued, input, metrics, sessions] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(popup_height),
            Constraint::Length(queued_height),
            Constraint::Length(composer_height),
            Constraint::Length(metrics_height),
            Constraint::Length(sessions_height),
        ])
        .areas(area);
        self.draw_transcript(frame, body);
        if queued.height > 0 {
            self.draw_queued(frame, queued);
        }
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
        // The mode rides on the composer's own border rather than the metrics
        // row, which a short terminal drops: how much the next turn may do
        // unasked is not something the user may be left guessing about. No
        // "message" label here — the empty box speaks for itself, and an
        // example prompt is ghosted inside it instead.
        let mut input_title = Vec::new();
        if self.active_run.is_some() {
            input_title.push(Span::styled(
                " Enter queues ",
                Style::default().fg(Color::DarkGray),
            ));
        }
        if let Some(badge) = self.conversation.approval.badge() {
            let prefix = if input_title.is_empty() { " " } else { "· " };
            input_title.push(Span::styled(
                format!("{prefix}{badge} "),
                self.approval_style(),
            ));
        }
        // The composer wraps on exact character boundaries so the cursor lands
        // where the text does at any width; word wrapping would desynchronize them.
        let columns = composer_columns(input.width);
        let rows = wrap_columns(&self.input, columns);
        let visible = COMPOSER_MAXIMUM_ROWS.min(input.height.saturating_sub(2).max(1) as usize);
        let cursor_row = self.cursor / usize::from(columns);
        let first = cursor_row.saturating_sub(visible.saturating_sub(1));
        let text = if self.input.is_empty() {
            vec![Line::styled(
                self.composer_hint,
                Style::default().fg(Color::DarkGray),
            )]
        } else {
            rows.iter()
                .skip(first)
                .take(visible)
                .map(|row| Line::raw(row.clone()))
                .collect::<Vec<_>>()
        };
        frame.render_widget(
            Paragraph::new(text).block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(Line::from(input_title))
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

    pub(super) fn composer_height(&self, width: u16) -> u16 {
        composer_height(self.input.chars().count(), width)
    }

    /// The messages waiting to be sent when the current turn ends, one per row.
    /// A queue longer than the area collapses its tail into a "+N more" line, so
    /// the count is honest however many are waiting.
    fn draw_queued(&self, frame: &mut Frame, area: Rect) {
        let total = self.queued.len();
        let cap = usize::from(area.height);
        let width = usize::from(area.width.saturating_sub(12).max(1));
        let shown = if total > cap {
            cap.saturating_sub(1)
        } else {
            total
        };
        let mut lines = self.queued[..shown]
            .iter()
            .map(|message| {
                Line::from(vec![
                    Span::styled("⏎ queued · ", Style::default().fg(Color::Yellow)),
                    Span::styled(
                        compact_title(message, width),
                        Style::default().fg(Color::Gray),
                    ),
                ])
            })
            .collect::<Vec<_>>();
        if total > shown {
            lines.push(Line::styled(
                format!("  … +{} more queued", total - shown),
                Style::default().fg(Color::DarkGray),
            ));
        }
        frame.render_widget(Paragraph::new(lines), area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_cursor_is_safe() {
        assert_eq!(char_byte("a🦆b", 2), 5)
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
    fn composer_wrap_keeps_a_row_for_a_cursor_past_the_last_column() {
        assert_eq!(wrap_columns("", 4), vec![""]);
        assert_eq!(wrap_columns("abcd", 4), vec!["abcd", ""]);
        assert_eq!(wrap_columns("abcde", 4), vec!["abcd", "e"]);
        assert_eq!(wrap_columns("a🦆b", 2), vec!["a🦆", "b"]);
    }
}
