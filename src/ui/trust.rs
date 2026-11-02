//! The dialog that asks whether a provider may work in this directory.

use super::screen::Screen;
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
    native_session: Option<usize>,
}

/// Applies `key` to the dialog, and says whether it answers the question.
///
/// Split from [`App::trust_key`] so the rules below can be tested: answering
/// needs a `DefaultTerminal` — to give the screen to a provider once the user
/// says yes — and a test cannot make one without taking over the terminal it is
/// being run from. Everything the safety rules are about happens here:
///
/// - `Enter` answers with whatever is focused and never sets it. The focus
///   starts on "No" ([`App::open_trust_dialog`]), so a reflex Enter declines.
/// - `Esc` is a decline, not a dismissal. There is no way to close this dialog
///   without answering it, because the prompt that raised it is waiting.
/// - Only `Space` touches `remember`. No answering key sets it, so "yes, just
///   this once" cannot become "yes, forever" by pressing `y`.
fn press(dialog: &mut TrustDialog, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
            dialog.trust = !dialog.trust;
            false
        }
        KeyCode::Char(' ') => {
            dialog.remember = !dialog.remember;
            false
        }
        KeyCode::Char('y') | KeyCode::Char('Y') => {
            dialog.trust = true;
            true
        }
        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
            dialog.trust = false;
            true
        }
        KeyCode::Enter => true,
        _ => false,
    }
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
    /// The directory the trust question is about. For a session worktree that
    /// is the directory it was made from — see [`Conversation::trust_root`] —
    /// and for anything else it is the directory itself.
    fn trust_root(&self) -> PathBuf {
        self.conversation.trust_root().to_path_buf()
    }

    /// The user's answer for the directory this session is answered for.
    pub(super) fn directory_trust(&self) -> Option<Trust> {
        self.orchestrator.directory_trust(&self.trust_root())
    }

    /// Workspace consent for the directory being worked in, if it was given —
    /// naming that directory, which for a session worktree is the worktree
    /// rather than the directory the question was asked about. A native CLI is
    /// opened in the worktree, and its own workspace guard will name it.
    pub(super) fn workspace_consent(&self) -> Option<crate::trust::WorkspaceConsent> {
        let consent = self.orchestrator.workspace_consent(&self.trust_root())?;
        if self.conversation.trust_root() == self.cwd {
            Some(consent)
        } else {
            consent.extended_to(&self.cwd)
        }
    }

    /// The startup question, about the directory the user opened — never about
    /// a worktree Ducky made, which they did not open and may not recognise.
    pub(super) fn workspace_request(&self) -> TrustRequest {
        preflight::workspace_request(&self.trust_root())
    }

    /// The trust question this directory raises, if any provider raises one.
    ///
    /// Codex speaks first because it refuses outright, where Vibe only loses
    /// AGENTS.md — the harder consequence is the one worth stating.
    pub(super) fn trust_question(&self) -> Option<TrustRequest> {
        if self.workspace_trust_required {
            return Some(self.workspace_request());
        }
        ProviderId::ALL
            .into_iter()
            .find_map(|provider| self.orchestrator.trust_request(provider, &self.cwd))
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
            native_session: None,
        });
    }

    /// Ask once for the selected directory before any native prewarm.
    pub(super) fn check_workspace_trust(&mut self) {
        if self.workspace_trust_required
            && self.workspace_dialog.is_none()
            && self.workspace_consent().is_none()
            && self.directory_trust() != Some(Trust::Untrusted)
        {
            self.open_trust_dialog(self.workspace_request(), None);
        }
    }

    pub(super) fn native_workspace_allowed(&mut self, index: usize) -> bool {
        if !self.workspace_trust_required {
            return true;
        }
        match self.directory_trust() {
            Some(Trust::Trusted) if self.workspace_consent().is_some() => true,
            Some(Trust::Untrusted) => {
                self.status_card("Workspace not trusted", self.workspace_request().declined());
                false
            }
            None | Some(Trust::Trusted) => {
                self.open_trust_dialog(self.workspace_request(), None);
                if let Some(dialog) = self.trust_dialog.as_mut() {
                    dialog.native_session = Some(index);
                }
                false
            }
        }
    }

    /// The trust dialog owns every key while it is open.
    ///
    /// Enter answers with the focused button, which starts on "No": a safety
    /// question must not be answerable by a reflex Enter.
    pub(super) async fn trust_key(&mut self, key: KeyEvent, screen: &mut dyn Screen) -> Result<()> {
        let Some(dialog) = self.trust_dialog.as_mut() else {
            return Ok(());
        };
        if press(dialog, key) {
            self.answer_trust(screen).await?;
        }
        Ok(())
    }

    /// Records the answer, then resends the prompt the question interrupted.
    pub(super) async fn answer_trust(&mut self, screen: &mut dyn Screen) -> Result<()> {
        let Some(dialog) = self.trust_dialog.take() else {
            return Ok(());
        };
        let trust = if dialog.trust {
            Trust::Trusted
        } else {
            Trust::Untrusted
        };
        let root = self.trust_root();
        let answer = if dialog.request.need == preflight::TrustNeed::Workspace {
            self.orchestrator
                .answer_workspace_trust(&root, trust, dialog.remember)
        } else {
            self.orchestrator
                .answer_directory_trust(&root, trust, dialog.remember)
        };
        if let Err(error) = answer {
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
        // The session's checkout waited on this answer: a worktree is written
        // into the repository's `.git`, and it is not written into one the user
        // has not vouched for. See `prepare_workspace`.
        if dialog.request.need == preflight::TrustNeed::Workspace && !self.workspace_ready {
            self.prepare_workspace().await;
        }
        // The user said yes to the question the prompt raised, so send it.
        if let Some(index) = dialog.native_session {
            self.open_session_at(index, screen).await;
            return Ok(());
        }
        match dialog.pending {
            Some(pending) => self.send(pending, screen).await,
            None => {
                self.prewarm_session(self.session_selection);
                Ok(())
            }
        }
    }
    pub(super) fn draw_trust_dialog(&self, frame: &mut Frame, dialog: &TrustDialog, area: Rect) {
        frame.render_widget(Clear, area);
        frame.render_widget(
            Block::default().style(
                Style::default()
                    .fg(theme().text)
                    .bg(theme().background_panel),
            ),
            area,
        );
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trust::preflight::TrustNeed;

    /// A dialog as [`App::open_trust_dialog`] builds one. The defaults are the
    /// thing under test, so they are not written out here — taking them from the
    /// real constructor is the whole point.
    fn dialog() -> TrustDialog {
        let temp = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open_at(temp.path().join("test.db")).unwrap();
        let orchestrator = Orchestrator::with_store(crate::Config::default(), true, store);
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.open_trust_dialog(
            TrustRequest {
                provider: ProviderId::Codex,
                need: TrustNeed::Refuses,
                directory: "/work".into(),
            },
            None,
        );
        app.trust_dialog.expect("the dialog was just opened")
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// `AGENTS.md`: "Default the dialog's focus to No and the checkbox to off. A
    /// safety question must not be answerable by a reflex Enter." Both halves of
    /// that are one assertion about a freshly opened dialog.
    #[test]
    fn a_safety_question_opens_focused_on_no_with_the_checkbox_off() {
        let dialog = dialog();
        assert!(!dialog.trust, "the dialog opened focused on Yes");
        assert!(!dialog.remember, "the dialog opened ready to remember");
    }

    /// The reflex. A user who hits Enter without reading has declined, and the
    /// directory is not trusted — not for the session, and not on disk.
    #[test]
    fn enter_on_an_unread_question_declines() {
        let mut dialog = dialog();
        assert!(press(&mut dialog, key(KeyCode::Enter)), "Enter must answer");
        assert!(!dialog.trust, "a reflex Enter trusted the directory");
        assert!(!dialog.remember, "a reflex Enter remembered the answer");
    }

    /// Esc is an answer, not an escape. The prompt that raised the question is
    /// waiting on one, so there is no way out of this dialog that leaves the
    /// question open.
    #[test]
    fn esc_declines_rather_than_dismissing_the_question() {
        let mut dialog = dialog();
        assert!(press(&mut dialog, key(KeyCode::Esc)));
        assert!(!dialog.trust);
    }

    /// Saying yes is one key, and it says yes to *this session*. Nothing about
    /// `y` touches the checkbox: "just this once" must never become "forever"
    /// because the user answered the question that was asked.
    #[test]
    fn answering_yes_never_also_remembers() {
        for code in [KeyCode::Char('y'), KeyCode::Char('Y')] {
            let mut dialog = dialog();
            assert!(press(&mut dialog, key(code)), "{code:?} must answer");
            assert!(dialog.trust, "{code:?} did not trust the directory");
            assert!(
                !dialog.remember,
                "{code:?} remembered an answer the user only gave for this session"
            );
        }
    }

    #[test]
    fn answering_no_is_one_key_too() {
        for code in [KeyCode::Char('n'), KeyCode::Char('N')] {
            let mut dialog = dialog();
            dialog.trust = true;
            assert!(press(&mut dialog, key(code)), "{code:?} must answer");
            assert!(!dialog.trust, "{code:?} left the directory trusted");
        }
    }

    /// Remembering is deliberate: it takes its own key, and that key never
    /// answers. A user toggling the checkbox has not yet said yes or no.
    #[test]
    fn the_checkbox_is_a_separate_decision_from_the_answer() {
        let mut dialog = dialog();

        assert!(
            !press(&mut dialog, key(KeyCode::Char(' '))),
            "Space answered the question instead of ticking the box"
        );
        assert!(dialog.remember, "Space did not tick the box");
        assert!(!dialog.trust, "Space moved the focus");

        assert!(!press(&mut dialog, key(KeyCode::Char(' '))));
        assert!(!dialog.remember, "Space did not untick the box");
    }

    /// Moving the focus is not answering, and the arrow keys are the only way to
    /// reach Yes without pressing `y`.
    #[test]
    fn moving_the_focus_does_not_answer() {
        for code in [
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Tab,
            KeyCode::BackTab,
        ] {
            let mut dialog = dialog();
            assert!(
                !press(&mut dialog, key(code)),
                "{code:?} answered the question instead of moving the focus"
            );
            assert!(dialog.trust, "{code:?} did not move the focus to Yes");
            assert!(!press(&mut dialog, key(code)));
            assert!(!dialog.trust, "{code:?} did not move the focus back to No");
        }
    }

    /// A key the dialog does not use is not an answer. Typing into a dialog with
    /// no text field must not resolve it.
    #[test]
    fn a_key_the_dialog_does_not_use_is_not_an_answer() {
        let mut dialog = dialog();
        for code in [KeyCode::Char('x'), KeyCode::Up, KeyCode::Char('1')] {
            assert!(
                !press(&mut dialog, key(code)),
                "{code:?} answered a safety question"
            );
        }
        assert!(!dialog.trust);
        assert!(!dialog.remember);
    }
}
