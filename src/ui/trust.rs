//! The dialog that asks whether a provider may work in this directory.

use super::*;

/// The "do you trust this directory?" question, waiting on an answer.
///
/// It holds the prompt that raised it, so answering resends that prompt rather
/// than making the user retype it. Nothing was spent to get here.
pub(super) struct TrustDialog {
    pub(super) request: TrustRequest,
    /// The "don't ask again" checkbox. Off by default: remembering an answer to
    /// a safety question is the deliberate choice, not the accident.
    pub(super) remember: bool,
    /// Which button is focused. Starts on "No", so a stray Enter cannot trust a
    /// directory by accident.
    pub(super) trust: bool,
    pub(super) pending: Option<PendingPrompt>,
}

/// A dialog button. The focused one is filled, so which key Enter presses is
/// legible at a glance and on a monochrome terminal.
pub(super) fn button(label: &str, focused: bool, color: Color) -> Span<'static> {
    let style = if focused {
        Style::default()
            .fg(theme().selected_text)
            .bg(color)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme().text_subtle)
    };
    Span::styled(label.to_owned(), style)
}
impl<'a> App<'a> {
    /// The trust question this directory raises, if any provider raises one.
    ///
    /// Codex speaks first because it refuses outright, where Vibe only loses
    /// AGENTS.md — the harder consequence is the one worth stating.
    pub(super) fn trust_question(&self) -> Option<TrustRequest> {
        ProviderId::ALL
            .into_iter()
            .find_map(|provider| preflight::request(provider, &self.cwd))
    }

    pub(super) fn open_trust_dialog(
        &mut self,
        request: TrustRequest,
        pending: Option<PendingPrompt>,
    ) {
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
    pub(super) async fn trust_key(
        &mut self,
        key: KeyEvent,
        terminal: &mut DefaultTerminal,
    ) -> Result<()> {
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
    pub(super) async fn answer_trust(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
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
    pub(super) fn draw_trust_dialog(&self, frame: &mut Frame, dialog: &TrustDialog, area: Rect) {
        frame.render_widget(Clear, area);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme().warning))
            .title(Span::styled(
                " Trust this directory? ",
                Style::default()
                    .fg(theme().warning)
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
                .style(Style::default().fg(theme().text_muted)),
            body,
        );

        let checkbox = if dialog.remember { "[x]" } else { "[ ]" };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    format!("{checkbox} "),
                    Style::default().fg(if dialog.remember {
                        theme().warning
                    } else {
                        theme().text_subtle
                    }),
                ),
                Span::styled(
                    "Don't ask again for this directory",
                    Style::default().fg(theme().text_muted),
                ),
            ])),
            remember,
        );

        frame.render_widget(
            Paragraph::new(Line::from(vec![
                button(" Yes, trust it ", dialog.trust, theme().warning),
                Span::raw("   "),
                button(" No ", !dialog.trust, theme().primary),
            ])),
            buttons,
        );

        frame.render_widget(
            Paragraph::new(Line::styled(
                "←/→ choose · Space toggles · Enter confirms · y/n answers · Esc declines",
                Style::default().fg(theme().text_subtle),
            )),
            footer,
        );
    }
}
