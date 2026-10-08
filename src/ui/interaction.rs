//! The modal that answers provider questions and approval requests.
//!
//! This is intentionally provider-neutral. Provider transports own protocol
//! details; the dialog receives an [`InteractionRequest`] and returns exactly
//! one typed [`InteractionResponse`] through the active turn's mailbox.

use super::*;
use crate::agent::interaction::{
    ApprovalDecision, InteractionKind, InteractionRequest, InteractionResponse,
};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct InteractionDialog {
    request: InteractionRequest,
    /// Which run stopped to ask. A turn can have a reviewer running beside the
    /// primary, and the answer belongs to whichever of them asked.
    role: RunRole,
    question: usize,
    choice: usize,
    /// The toggled options for a multi-select question. Empty for a single-select
    /// one, which is answered by the highlighted [`choice`](Self::choice) instead.
    selected: BTreeSet<usize>,
    answer: String,
    answers: BTreeMap<String, Vec<String>>,
    approve: bool,
    session: bool,
}

impl InteractionDialog {
    pub(super) fn new(role: RunRole, request: InteractionRequest) -> Self {
        Self {
            request,
            role,
            question: 0,
            choice: 0,
            selected: BTreeSet::new(),
            answer: String::new(),
            answers: BTreeMap::new(),
            // A safety decision never defaults to approval.
            approve: false,
            session: false,
        }
    }

    /// The question on screen, and which run is waiting on it. Read when a mode
    /// raised mid-turn turns out to answer it — see [`App::raise_approval`].
    pub(super) fn pending(&self) -> (RunRole, &InteractionRequest) {
        (self.role, &self.request)
    }

    fn current_question(&self) -> Option<&crate::agent::interaction::Question> {
        match &self.request.kind {
            InteractionKind::Questions { questions } => questions.get(self.question),
            InteractionKind::Approval { .. } | InteractionKind::PlanReview { .. } => None,
        }
    }

    fn response(&self) -> InteractionResponse {
        match &self.request.kind {
            InteractionKind::Questions { .. } => InteractionResponse::Answers {
                id: self.request.id.clone(),
                answers: self.answers.clone(),
            },
            InteractionKind::Approval { allow_session, .. } => InteractionResponse::Approval {
                id: self.request.id.clone(),
                decision: if self.approve && self.session && *allow_session {
                    ApprovalDecision::ApproveForSession
                } else if self.approve {
                    ApprovalDecision::ApproveOnce
                } else {
                    ApprovalDecision::Decline
                },
            },
            InteractionKind::PlanReview { .. } => InteractionResponse::PlanReview {
                id: self.request.id.clone(),
                approved: self.approve,
                feedback: (!self.answer.trim().is_empty()).then(|| self.answer.clone()),
            },
        }
    }

    /// The keypress handling, split out from [`App::interaction_key`] so the
    /// dialog's behaviour can be tested without a terminal or an orchestrator.
    /// Returns whether the dialog is finished and should send its response.
    pub(super) fn key(&mut self, key: KeyEvent) -> bool {
        match &self.request.kind {
            InteractionKind::Questions { .. } => match key.code {
                KeyCode::Up => {
                    self.choice = self.choice.saturating_sub(1);
                    false
                }
                KeyCode::Down => {
                    let options = self
                        .current_question()
                        .map_or(0, |question| question.options.len());
                    self.choice = (self.choice + 1).min(options.saturating_sub(1));
                    false
                }
                KeyCode::Backspace => {
                    self.answer.pop();
                    false
                }
                // Space toggles the highlighted option on a multi-select question;
                // on a single-select one there is nothing to toggle, so it is just
                // another character the user can type into a free-form answer.
                KeyCode::Char(' ')
                    if self
                        .current_question()
                        .is_some_and(|question| question.multi_select) =>
                {
                    if !self.selected.remove(&self.choice) {
                        self.selected.insert(self.choice);
                    }
                    false
                }
                KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.answer.push(character);
                    false
                }
                KeyCode::Esc => {
                    if let Some(question) = self.current_question() {
                        let id = question.id.clone();
                        self.answers.insert(id, Vec::new());
                    }
                    true
                }
                KeyCode::Enter => self.accept_question(),
                _ => false,
            },
            InteractionKind::Approval { allow_session, .. } => {
                let allow_session = *allow_session;
                match key.code {
                    KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                        self.approve = !self.approve;
                        false
                    }
                    KeyCode::Char(' ') if allow_session && self.approve => {
                        self.session = !self.session;
                        false
                    }
                    KeyCode::Char('y') | KeyCode::Char('Y') => {
                        self.approve = true;
                        true
                    }
                    KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                        self.approve = false;
                        true
                    }
                    KeyCode::Enter => true,
                    _ => false,
                }
            }
            InteractionKind::PlanReview { .. } => match key.code {
                KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                    self.approve = !self.approve;
                    false
                }
                KeyCode::Backspace => {
                    self.answer.pop();
                    false
                }
                KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.answer.push(character);
                    false
                }
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.approve = true;
                    true
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    self.approve = false;
                    true
                }
                KeyCode::Enter => true,
                _ => false,
            },
        }
    }

    /// The dialog's rendered parts: its title, the body the user reads, and the
    /// key-hint footer. Split out from drawing so the box can be *measured* with
    /// the same text it will show — an approval for a one-line command must not
    /// open a full-height modal over thirty rows of nothing.
    pub(super) fn content(&self) -> (String, String, &'static str) {
        match &self.request.kind {
            InteractionKind::Questions { questions } => {
                let question = self.current_question();
                let multi = question.is_some_and(|question| question.multi_select);
                // When several questions arrive together, the header carries a
                // "2/4" so the user knows how far through the set they are.
                let title = question.map_or(" Provider question ".to_owned(), |question| {
                    if questions.len() > 1 {
                        format!(
                            " {} ({}/{}) ",
                            question.header,
                            self.question + 1,
                            questions.len()
                        )
                    } else {
                        format!(" {} ", question.header)
                    }
                });
                // The menu itself is drawn as styled rows by `question_view`; this
                // string is only the height/measurement and accessibility fallback.
                let body = question.map_or_else(String::new, |question| question.prompt.clone());
                let footer = if multi {
                    "↑/↓ navigate · Space toggles · type to add · Enter submits · Esc cancels"
                } else {
                    "↑/↓ navigate · type to answer · Enter selects · Esc cancels"
                };
                (title, body, footer)
            }
            InteractionKind::Approval {
                title,
                detail,
                allow_session,
            } => {
                let session = allow_session
                    .then(|| {
                        format!(
                            "\n\n[{}] Approve matching requests for this session",
                            if self.session { "x" } else { " " }
                        )
                    })
                    .unwrap_or_default();
                (
                    title.clone(),
                    format!("{detail}{session}"),
                    "←/→ choose · Space remembers · Enter confirms · y/n answers · Esc declines",
                )
            }
            InteractionKind::PlanReview { plan } => (
                " Review plan ".to_owned(),
                format!("{plan}\n\nFeedback: {}", self.answer),
                "←/→ choose · type feedback · Enter confirms · y/n answers · Esc declines",
            ),
        }
    }

    /// The question drawn as a menu: a bold prompt, then numbered rows with a
    /// cursor on the highlighted one, a checkbox on each when several answers are
    /// allowed, a dim description under each label, and a free-form row for
    /// typing your own. Empty for anything that is not a question, which is how
    /// the drawing and sizing code tells the two layouts apart.
    fn question_view(&self) -> Vec<Line<'static>> {
        let Some(question) = self.current_question() else {
            return Vec::new();
        };
        let accent = theme().warning;
        let mut lines = vec![
            Line::styled(
                question.prompt.clone(),
                Style::default()
                    .fg(theme().text)
                    .add_modifier(Modifier::BOLD),
            ),
            Line::raw(""),
        ];
        for (index, choice) in question.options.iter().enumerate() {
            let highlighted = index == self.choice;
            // What reads as "picked": the ticked boxes when many answers are
            // allowed, the row the cursor sits on when only one is.
            let chosen = if question.multi_select {
                self.selected.contains(&index)
            } else {
                highlighted
            };
            let mut spans = vec![Span::styled(
                if highlighted { "❭ " } else { "  " },
                Style::default().fg(accent).add_modifier(Modifier::BOLD),
            )];
            if question.multi_select {
                spans.push(Span::styled(
                    if chosen { "[x] " } else { "[ ] " },
                    Style::default().fg(if chosen { accent } else { theme().text_subtle }),
                ));
            }
            spans.push(Span::styled(
                format!("{}. ", index + 1),
                Style::default().fg(if chosen { accent } else { theme().text_subtle }),
            ));
            spans.push(Span::styled(
                choice.label.clone(),
                if chosen {
                    Style::default().fg(accent).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().add_modifier(Modifier::BOLD)
                },
            ));
            lines.push(Line::from(spans));
            if !choice.description.is_empty() {
                lines.push(Line::styled(
                    format!("     {}", choice.description),
                    Style::default().fg(theme().text_subtle),
                ));
            }
        }
        // The escape hatch from the menu: type your own answer. A secret one is
        // masked, and an empty one shows the prompt to type rather than a blank.
        if question.allow_other {
            let number = question.options.len() + 1;
            let mut spans = vec![Span::styled(
                format!("  {number}. "),
                Style::default().fg(theme().text_subtle),
            )];
            if self.answer.is_empty() {
                spans.push(Span::styled(
                    "Type something…",
                    Style::default()
                        .fg(theme().text_subtle)
                        .add_modifier(Modifier::ITALIC),
                ));
            } else if question.secret {
                spans.push(Span::styled(
                    "•".repeat(self.answer.chars().count()),
                    Style::default().fg(theme().text_muted),
                ));
            } else {
                spans.push(Span::styled(
                    self.answer.clone(),
                    Style::default().fg(theme().text),
                ));
                spans.push(Span::styled("▏", Style::default().fg(accent)));
            }
            lines.push(Line::from(spans));
        }
        lines
    }

    fn accept_question(&mut self) -> bool {
        let Some(question) = self.current_question().cloned() else {
            return true;
        };
        // A multi-select answer is every toggled label plus any free-form text the
        // user typed; a single-select one is the typed answer if there is one, and
        // otherwise the highlighted option.
        let values = if question.multi_select {
            let mut values = self
                .selected
                .iter()
                .filter_map(|&index| question.options.get(index))
                .map(|choice| choice.label.clone())
                .collect::<Vec<_>>();
            if !self.answer.trim().is_empty() {
                values.push(self.answer.trim().to_owned());
            }
            // Nothing picked and nothing typed: the user has not answered yet, so
            // Enter is a no-op rather than an empty answer.
            if values.is_empty() {
                return false;
            }
            values
        } else if !self.answer.trim().is_empty() {
            vec![self.answer.clone()]
        } else if let Some(choice) = question.options.get(self.choice) {
            vec![choice.label.clone()]
        } else {
            return false;
        };
        self.answers.insert(question.id, values);
        self.question += 1;
        self.choice = 0;
        self.selected.clear();
        self.answer.clear();
        self.current_question().is_none()
    }
}

/// What the transcript says the user decided.
///
/// Written from the response Ducky actually sent, rather than from what the
/// dialog was showing: these words are the record of the decision, and a record
/// that can drift from the decision is worse than none.
pub(super) fn decision(response: &InteractionResponse) -> String {
    match response {
        InteractionResponse::Approval { decision, .. } => match decision {
            ApprovalDecision::ApproveOnce => "you approved this",
            ApprovalDecision::ApproveForSession => "you approved this for the session",
            ApprovalDecision::Decline => "you declined this",
            ApprovalDecision::Cancel => "you cancelled this",
        }
        .to_owned(),
        InteractionResponse::PlanReview { approved: true, .. } => {
            "you approved the plan".to_owned()
        }
        InteractionResponse::PlanReview { .. } => "you asked for changes".to_owned(),
        InteractionResponse::Answers { answers, .. } => {
            let given = answers.values().filter(|given| !given.is_empty()).count();
            match given {
                0 => "you left this unanswered".to_owned(),
                1 => "you answered".to_owned(),
                many => format!("you answered {many} questions"),
            }
        }
    }
}

/// The smallest area that holds this dialog, anchored to the bottom of the
/// screen where the composer sits. An approval is one more line under the tool
/// it is about, not a modal that buries the whole transcript: the box grows to
/// its content and no further, so a one-line command does not open thirty rows
/// of nothing.
pub(super) fn interaction_area(area: Rect, dialog: &InteractionDialog) -> Rect {
    let horizontal = if area.width >= 60 { 2 } else { 0 };
    let width = area.width.saturating_sub(horizontal * 2).max(1);
    // A border column each side, and the block pads one more column inside.
    let inner_width = width.saturating_sub(4).max(1);
    // A question is a menu with a hint under it; an approval also has a row of
    // buttons. So a question spends the body, one hint row and two borders,
    // and an approval one row more.
    let question = dialog.question_view();
    let (body_height, chrome) = if question.is_empty() {
        let (_, body, _) = dialog.content();
        let height = wrapped_height(
            &Paragraph::new(body).wrap(Wrap { trim: false }),
            inner_width,
        );
        (height, 4)
    } else {
        let height = wrapped_height(
            &Paragraph::new(Text::from(question)).wrap(Wrap { trim: false }),
            inner_width,
        );
        (height, 3)
    };
    let height = body_height.saturating_add(chrome);
    // Never take the whole screen: keep a few rows of transcript above, so the
    // question stays attached to the work that raised it.
    let ceiling = area.height.saturating_sub(4).max(3);
    let height = height.clamp(3, ceiling);
    Rect {
        x: area.x + horizontal,
        y: area.bottom().saturating_sub(height),
        width,
        height,
    }
}

/// The answer the live approval mode gives on the user's behalf, if any.
///
/// This is what makes Shift+Tab into auto-approve take hold of the turn that is
/// already running rather than only the next one: a provider with an interactive
/// transport routes each tool call back to Ducky, so a request that arrives after
/// the mode was raised can simply be told yes without stopping for a dialog.
///
/// Only a tool-call approval is ever auto-answered. A question needs a real
/// answer, and a plan review is a judgment auto-approve was never asked to make —
/// both still stop for the user.
pub(super) fn auto_response(
    mode: ApprovalMode,
    request: &InteractionRequest,
) -> Option<InteractionResponse> {
    match (mode, &request.kind) {
        (ApprovalMode::AutoApprove, InteractionKind::Approval { .. }) => {
            Some(InteractionResponse::Approval {
                id: request.id.clone(),
                decision: ApprovalDecision::ApproveOnce,
            })
        }
        _ => None,
    }
}

impl<'a> App<'a> {
    /// Answer a provider's request without asking, when the approval mode the
    /// user raised mid-turn already covers it (see [`auto_response`]). Returns
    /// whether the request was handled, so the caller knows to skip the dialog.
    pub(super) fn auto_answer_interaction(
        &mut self,
        role: RunRole,
        request: &InteractionRequest,
    ) -> bool {
        let Some(response) = auto_response(self.conversation.approval, request) else {
            return false;
        };
        // Settle before sending, exactly as answer_interaction does: sending
        // unblocks the provider, and the transcript must show the decision before
        // its consequences begin arriving underneath it.
        self.settle_interaction(role, &response);
        if let Some(sender) = self.interaction_responses.as_ref() {
            let _ = sender.send(response);
        }
        true
    }

    /// Cycle the approval mode, and let the new one answer the question already
    /// on screen if it covers it.
    ///
    /// Raising the mode while a provider is stopped waiting is the whole point of
    /// the key being live mid-turn: the user is looking at the request they no
    /// longer want to be asked about. Cycling alone would leave that one still
    /// sitting there needing a separate keypress, so auto-approve takes it too —
    /// through the same [`auto_response`] every later request goes through, so
    /// the dialog and the mode can never disagree about what a mode approves.
    pub(super) fn raise_approval(&mut self) {
        self.cycle_approval();
        let Some((role, request)) = self
            .interaction_dialog
            .as_ref()
            .map(|dialog| dialog.pending())
            .map(|(role, request)| (role, request.clone()))
        else {
            return;
        };
        if auto_response(self.conversation.approval, &request).is_some() {
            self.interaction_dialog = None;
            self.auto_answer_interaction(role, &request);
        }
    }

    pub(super) fn open_interaction_dialog(&mut self, role: RunRole, request: InteractionRequest) {
        self.panel = None;
        self.resume_picker = None;
        self.activity = "Primary: waiting on you".into();
        self.status = "provider needs your input".into();
        self.interaction_dialog = Some(InteractionDialog::new(role, request));
    }

    pub(super) fn interaction_key(&mut self, key: KeyEvent) {
        let Some(dialog) = self.interaction_dialog.as_mut() else {
            return;
        };
        if dialog.key(key) {
            self.answer_interaction();
        }
    }

    fn answer_interaction(&mut self) {
        let Some(dialog) = self.interaction_dialog.take() else {
            return;
        };
        let response = dialog.response();
        // The transcript is settled before the answer is sent, not after: sending
        // unblocks the provider, which starts narrating again immediately, and the
        // question it was blocked on must not still read "waiting on you" when
        // its consequences are already being drawn underneath it.
        self.settle_interaction(dialog.role, &response);
        let Some(sender) = self.interaction_responses.as_ref() else {
            self.status_card(
                "Provider interaction failed",
                "The provider response channel closed.",
            );
            return;
        };
        if sender.send(response).is_err() {
            self.status_card(
                "Provider interaction failed",
                "The provider is no longer waiting for this response.",
            );
        }
    }

    /// Writes the user's decision into the run that asked for it.
    fn settle_interaction(&mut self, role: RunRole, response: &InteractionResponse) {
        let entry = self
            .active_run
            .as_ref()
            .and_then(|run| run.entry(role))
            .and_then(|entry| self.entries.get_mut(entry));
        if let Some(Entry::Run(run)) = entry {
            run.answer_interaction(response.id(), decision(response));
        }
    }

    pub(super) fn draw_interaction_dialog(
        &self,
        frame: &mut Frame,
        dialog: &InteractionDialog,
        area: Rect,
    ) {
        frame.render_widget(Clear, area);
        let (title, body, footer) = dialog.content();
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme().warning))
            .title(Span::styled(
                title,
                Style::default()
                    .fg(theme().warning)
                    .add_modifier(Modifier::BOLD),
            ))
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        // A question is a menu answered by moving a cursor, so it draws its own
        // rows and skips the Approve/Decline buttons entirely — those belong to
        // an approval, where the whole decision is yes-or-no.
        let question = dialog.question_view();
        if !question.is_empty() {
            let [content, hint] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);
            frame.render_widget(
                Paragraph::new(Text::from(question)).wrap(Wrap { trim: false }),
                content,
            );
            frame.render_widget(
                Paragraph::new(Line::styled(
                    footer,
                    Style::default().fg(theme().text_subtle),
                )),
                hint,
            );
            return;
        }

        let [content, buttons, hint] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        frame.render_widget(
            Paragraph::new(body)
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(theme().text_muted)),
            content,
        );
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                button(" Approve ", dialog.approve, theme().warning),
                Span::raw("   "),
                button(" Decline ", !dialog.approve, theme().primary),
            ])),
            buttons,
        );
        frame.render_widget(
            Paragraph::new(Line::styled(
                footer,
                Style::default().fg(theme().text_subtle),
            )),
            hint,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::interaction::{Choice, InteractionId, Question};

    fn approval(allow_session: bool) -> InteractionDialog {
        InteractionDialog::new(
            RunRole::Primary,
            InteractionRequest {
                id: InteractionId("1".into()),
                kind: InteractionKind::Approval {
                    title: "Approve command?".into(),
                    detail: "rm -rf /".into(),
                    allow_session,
                },
            },
        )
    }

    fn press(dialog: &mut InteractionDialog, code: KeyCode) -> bool {
        dialog.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn approval_request() -> InteractionRequest {
        InteractionRequest {
            id: InteractionId("tool-1".into()),
            kind: InteractionKind::Approval {
                title: "Approve Bash?".into(),
                detail: "rm -rf /".into(),
                allow_session: true,
            },
        }
    }

    /// The bug this fixes: cycling into auto-approve while a turn was working left
    /// the next tool call still asking, because the running provider had been
    /// launched under the old mode. The interactive transports route each call
    /// back to Ducky, so the live mode gets to answer for the user instead.
    #[test]
    fn auto_approve_answers_a_tool_call_without_asking() {
        let response = auto_response(ApprovalMode::AutoApprove, &approval_request())
            .expect("auto-approve answers the tool call");
        assert_eq!(
            response,
            InteractionResponse::Approval {
                id: InteractionId("tool-1".into()),
                decision: ApprovalDecision::ApproveOnce,
            }
        );
    }

    /// Every other mode still stops for the user: auto-approve is the only one
    /// that waives the prompt.
    #[test]
    fn other_modes_still_ask() {
        for mode in [
            ApprovalMode::Ask,
            ApprovalMode::Plan,
            ApprovalMode::AcceptEdits,
        ] {
            assert!(
                auto_response(mode, &approval_request()).is_none(),
                "{mode:?} must not auto-approve a tool call",
            );
        }
    }

    /// A question and a plan review are not tool-call approvals: auto-approve was
    /// never asked to answer them for the user, so both still surface in that mode.
    #[test]
    fn auto_approve_leaves_questions_and_plans_to_the_user() {
        let question = InteractionRequest {
            id: InteractionId("q".into()),
            kind: InteractionKind::Questions { questions: vec![] },
        };
        let plan = InteractionRequest {
            id: InteractionId("p".into()),
            kind: InteractionKind::PlanReview {
                plan: "do X".into(),
            },
        };
        assert!(auto_response(ApprovalMode::AutoApprove, &question).is_none());
        assert!(auto_response(ApprovalMode::AutoApprove, &plan).is_none());
    }

    /// An approval for a one-line command is a few rows pinned to the bottom of
    /// the screen, not a modal that buries the whole transcript: the box is sized
    /// to its content, and the tall screen above it stays for the transcript.
    #[test]
    fn a_short_approval_is_a_small_box_at_the_bottom() {
        let area = Rect::new(0, 0, 120, 40);
        let dialog = approval(true);
        let rect = interaction_area(area, &dialog);
        assert!(
            rect.height <= 10,
            "a one-line command must not open a 40-row modal: {}",
            rect.height
        );
        assert_eq!(
            rect.y + rect.height,
            area.bottom(),
            "the box sits at the bottom where the composer is"
        );
        // Room is left above for the transcript that raised the question.
        assert!(rect.y > area.y + 20, "most of the screen stays transcript");
    }

    /// A long question still fits on screen: the box grows to its content but is
    /// capped so it can never take the whole terminal and leave nothing above.
    #[test]
    fn a_long_question_grows_but_never_fills_the_screen() {
        let area = Rect::new(0, 0, 80, 24);
        let plan = (0..200)
            .map(|n| format!("step {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let dialog = InteractionDialog::new(
            RunRole::Primary,
            InteractionRequest {
                id: InteractionId("1".into()),
                kind: InteractionKind::PlanReview { plan },
            },
        );
        let rect = interaction_area(area, &dialog);
        assert!(rect.height < area.height, "some transcript always survives");
        assert!(rect.height >= 3, "and it is always at least a usable box");
    }

    /// The whole safety story in one test: a reflex Enter on a dialog the user
    /// has not read must not approve anything. Decline is focused, so Enter
    /// confirms the decline.
    #[test]
    fn enter_on_an_unread_approval_declines() {
        let mut dialog = approval(true);
        assert!(press(&mut dialog, KeyCode::Enter));
        assert_eq!(
            dialog.response(),
            InteractionResponse::Approval {
                id: InteractionId("1".into()),
                decision: ApprovalDecision::Decline,
            }
        );
    }

    #[test]
    fn esc_declines_and_y_approves_once() {
        let mut dialog = approval(true);
        assert!(press(&mut dialog, KeyCode::Esc));
        assert!(matches!(
            dialog.response(),
            InteractionResponse::Approval {
                decision: ApprovalDecision::Decline,
                ..
            }
        ));

        let mut dialog = approval(true);
        assert!(press(&mut dialog, KeyCode::Char('y')));
        assert!(matches!(
            dialog.response(),
            InteractionResponse::Approval {
                decision: ApprovalDecision::ApproveOnce,
                ..
            }
        ));
    }

    /// "Remember this" is only reachable once the user has actually chosen to
    /// approve, and only when the provider allows a session-scoped answer.
    #[test]
    fn approving_for_the_session_takes_two_deliberate_keys() {
        let mut dialog = approval(true);
        // Space before approving does nothing: there is nothing to remember yet.
        assert!(!press(&mut dialog, KeyCode::Char(' ')));
        assert!(!dialog.session);

        press(&mut dialog, KeyCode::Right); // focus Approve
        assert!(!press(&mut dialog, KeyCode::Char(' ')));
        assert!(press(&mut dialog, KeyCode::Enter));
        assert!(matches!(
            dialog.response(),
            InteractionResponse::Approval {
                decision: ApprovalDecision::ApproveForSession,
                ..
            }
        ));
    }

    /// A provider that does not offer a session-scoped answer must never receive
    /// one, however the user pressed the keys.
    #[test]
    fn a_session_answer_is_impossible_when_the_provider_forbids_it() {
        let mut dialog = approval(false);
        press(&mut dialog, KeyCode::Right);
        press(&mut dialog, KeyCode::Char(' '));
        assert!(press(&mut dialog, KeyCode::Enter));
        assert!(matches!(
            dialog.response(),
            InteractionResponse::Approval {
                decision: ApprovalDecision::ApproveOnce,
                ..
            }
        ));
    }

    fn questions() -> InteractionDialog {
        InteractionDialog::new(
            RunRole::Primary,
            InteractionRequest {
                id: InteractionId("7".into()),
                kind: InteractionKind::Questions {
                    questions: vec![
                        Question {
                            id: "db".into(),
                            header: "Database".into(),
                            prompt: "Which database?".into(),
                            options: vec![
                                Choice {
                                    label: "Postgres".into(),
                                    description: "recommended".into(),
                                },
                                Choice {
                                    label: "SQLite".into(),
                                    description: "embedded".into(),
                                },
                            ],
                            allow_other: true,
                            secret: false,
                            multi_select: false,
                        },
                        Question {
                            id: "name".into(),
                            header: "Name".into(),
                            prompt: "Project name?".into(),
                            options: vec![],
                            allow_other: true,
                            secret: false,
                            multi_select: false,
                        },
                    ],
                },
            },
        )
    }

    /// Several questions arrive as one request, so the dialog is only finished
    /// once the last one is answered.
    #[test]
    fn choosing_an_option_then_typing_an_answer_walks_every_question() {
        let mut dialog = questions();
        press(&mut dialog, KeyCode::Down);
        assert!(
            !press(&mut dialog, KeyCode::Enter),
            "one question answered, one to go"
        );

        for character in "ducky".chars() {
            press(&mut dialog, KeyCode::Char(character));
        }
        assert!(press(&mut dialog, KeyCode::Enter), "that was the last one");

        let InteractionResponse::Answers { answers, .. } = dialog.response() else {
            panic!("answers")
        };
        assert_eq!(answers["db"], vec!["SQLite"]);
        assert_eq!(answers["name"], vec!["ducky"]);
    }

    /// Typing beats the highlighted choice: the free-form answer is what the
    /// user actually wrote.
    #[test]
    fn a_typed_answer_wins_over_the_highlighted_choice() {
        let mut dialog = questions();
        for character in "MySQL".chars() {
            press(&mut dialog, KeyCode::Char(character));
        }
        press(&mut dialog, KeyCode::Enter);
        let InteractionResponse::Answers { answers, .. } = dialog.response() else {
            panic!("answers")
        };
        assert_eq!(answers["db"], vec!["MySQL"]);
    }

    /// Esc on a question is a refusal to answer, not an empty answer.
    #[test]
    fn esc_on_a_question_answers_nothing() {
        let mut dialog = questions();
        assert!(press(&mut dialog, KeyCode::Esc));
        let InteractionResponse::Answers { answers, .. } = dialog.response() else {
            panic!("answers")
        };
        assert!(answers["db"].is_empty());
    }

    fn multi_question() -> InteractionDialog {
        InteractionDialog::new(
            RunRole::Primary,
            InteractionRequest {
                id: InteractionId("m".into()),
                kind: InteractionKind::Questions {
                    questions: vec![Question {
                        id: "features".into(),
                        header: "Features".into(),
                        prompt: "Which features?".into(),
                        options: vec![
                            Choice {
                                label: "Auth".into(),
                                description: "sign-in".into(),
                            },
                            Choice {
                                label: "Billing".into(),
                                description: "payments".into(),
                            },
                            Choice {
                                label: "Search".into(),
                                description: "find things".into(),
                            },
                        ],
                        allow_other: true,
                        secret: false,
                        multi_select: true,
                    }],
                },
            },
        )
    }

    /// A multi-select question collects every toggled option, so Space is a
    /// checkbox rather than a character typed into the free-form answer.
    #[test]
    fn space_toggles_options_on_a_multi_select_question() {
        let mut dialog = multi_question();
        press(&mut dialog, KeyCode::Char(' ')); // toggle Auth (index 0)
        press(&mut dialog, KeyCode::Down);
        press(&mut dialog, KeyCode::Down);
        press(&mut dialog, KeyCode::Char(' ')); // toggle Search (index 2)
        assert!(
            press(&mut dialog, KeyCode::Enter),
            "only question, so finished"
        );

        let InteractionResponse::Answers { answers, .. } = dialog.response() else {
            panic!("answers")
        };
        assert_eq!(answers["features"], vec!["Auth", "Search"]);
    }

    /// A typed answer joins the toggled options rather than replacing them: on a
    /// multi-select question every chosen thing is part of the answer.
    #[test]
    fn a_typed_answer_adds_to_the_toggled_options() {
        let mut dialog = multi_question();
        press(&mut dialog, KeyCode::Char(' ')); // toggle Auth
        for character in "SSO".chars() {
            press(&mut dialog, KeyCode::Char(character));
        }
        press(&mut dialog, KeyCode::Enter);
        let InteractionResponse::Answers { answers, .. } = dialog.response() else {
            panic!("answers")
        };
        assert_eq!(answers["features"], vec!["Auth", "SSO"]);
    }

    /// Enter with nothing chosen on a multi-select question is a no-op, not an
    /// empty answer: the user has not decided yet.
    #[test]
    fn enter_with_no_selection_on_a_multi_select_waits() {
        let mut dialog = multi_question();
        assert!(
            !press(&mut dialog, KeyCode::Enter),
            "nothing picked, so nothing to submit"
        );
    }

    /// The flattened text of the drawn menu, so a test can read what the user
    /// would see without a terminal.
    fn view(dialog: &InteractionDialog) -> String {
        dialog
            .question_view()
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The rendered menu, not a wall of JSON — the failure this feature exists to
    /// fix. A multi-select question shows checkboxes and its footer says Space
    /// toggles; a set of questions shows how far through it the user is.
    #[test]
    fn a_multi_select_question_renders_as_checkboxes_with_progress() {
        let mut dialog = InteractionDialog::new(
            RunRole::Primary,
            InteractionRequest {
                id: InteractionId("q".into()),
                kind: InteractionKind::Questions {
                    questions: vec![
                        multi_question_only(),
                        Question {
                            id: "later".into(),
                            header: "Later".into(),
                            prompt: "And then?".into(),
                            options: vec![],
                            allow_other: true,
                            secret: false,
                            multi_select: false,
                        },
                    ],
                },
            },
        );
        press(&mut dialog, KeyCode::Char(' ')); // toggle the first option
        let (title, _, footer) = dialog.content();
        let body = view(&dialog);
        assert!(
            title.contains("(1/2)"),
            "shows progress through the set: {title}"
        );
        assert!(
            body.contains("[x]"),
            "the toggled option is a ticked box: {body}"
        );
        assert!(
            body.contains("[ ]"),
            "the untoggled options are empty boxes: {body}"
        );
        assert!(
            !body.contains('{'),
            "no raw JSON leaks into the body: {body}"
        );
        assert!(
            footer.contains("Space"),
            "the footer explains the checkbox key"
        );
    }

    /// A single-select question is a radio menu: a cursor marks the highlighted
    /// row, there are no checkboxes, and a free-form row invites your own answer.
    #[test]
    fn a_single_select_question_is_a_cursor_menu_with_a_free_form_row() {
        let dialog = questions();
        let body = view(&dialog);
        assert!(
            body.contains('❭'),
            "the highlighted option has a cursor: {body}"
        );
        assert!(body.contains("1. Postgres"), "options are numbered: {body}");
        assert!(
            body.contains("recommended"),
            "descriptions are shown: {body}"
        );
        assert!(
            body.contains("Type something"),
            "a free-form answer is offered: {body}"
        );
        assert!(
            !body.contains("[ ]"),
            "a single-select menu has no checkboxes: {body}"
        );
    }

    /// The cursor moving is visible in the drawn menu, not just in internal state.
    #[test]
    fn moving_the_cursor_moves_the_marker() {
        let mut dialog = questions();
        assert!(
            view(&dialog).contains("❭ 1. "),
            "starts on the first option"
        );
        press(&mut dialog, KeyCode::Down);
        let body = view(&dialog);
        assert!(body.contains("❭ 2. "), "the cursor followed Down: {body}");
        assert!(!body.contains("❭ 1. "), "and left the first row: {body}");
    }

    fn multi_question_only() -> Question {
        Question {
            id: "features".into(),
            header: "Features".into(),
            prompt: "Which features?".into(),
            options: vec![
                Choice {
                    label: "Auth".into(),
                    description: "sign-in".into(),
                },
                Choice {
                    label: "Billing".into(),
                    description: "payments".into(),
                },
            ],
            allow_other: true,
            secret: false,
            multi_select: true,
        }
    }

    /// The whole feature, against the real Codex: it asks, *this dialog* answers
    /// by keypress, and the command runs.
    ///
    /// This is in-crate rather than in `tests/` because [`InteractionDialog`] is
    /// `pub(super)` and should stay that way — widening the UI's encapsulation to
    /// let a test reach in would be the tail wagging the dog.
    ///
    /// It spends Codex quota, so it is ignored by default:
    ///
    /// ```sh
    /// cargo test --lib -- --ignored --nocapture the_dialog_answers
    /// ```
    #[tokio::test]
    #[ignore = "spends Codex quota and requires an authenticated `codex` CLI"]
    async fn the_dialog_answers_a_real_codex_approval_request() {
        use crate::provider::{RunRequest, approval::ApprovalMode, interactive::codex};
        use std::sync::Arc;
        use tokio::sync::{Mutex, mpsc};

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("hello.txt"), "ducky was here\n").unwrap();

        let (events, mut incoming) = mpsc::unbounded_channel();
        let (answers, answers_rx) = mpsc::unbounded_channel();
        let interactions = Arc::new(Mutex::new(answers_rx));

        // Stand in for the event loop: when a request arrives, open the real
        // dialog and press the real keys a user would press.
        let user = tokio::spawn(async move {
            let mut approved = 0usize;
            let mut prose = String::new();
            while let Some(event) = incoming.recv().await {
                match event {
                    RunEvent::InteractionRequested { request, .. } => {
                        let mut dialog = InteractionDialog::new(RunRole::Primary, request);
                        // Exactly what a user does: focus Approve, then confirm.
                        assert!(!dialog.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE)));
                        assert!(dialog.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
                        let response = dialog.response();
                        assert!(
                            matches!(
                                response,
                                InteractionResponse::Approval {
                                    decision: ApprovalDecision::ApproveOnce,
                                    ..
                                }
                            ),
                            "two keys approve once, and nothing more: {response:?}"
                        );
                        approved += 1;
                        answers.send(response).unwrap();
                    }
                    RunEvent::Text { chunk, .. } => prose.push_str(&chunk),
                    _ => {}
                }
            }
            (approved, prose)
        });

        let output = codex::run_turn(
            "codex",
            RunRequest::new(
                "Run `cat hello.txt` and tell me exactly what the file says. \
                 Do not use any other tool.",
                dir.path(),
            )
            .approval(ApprovalMode::Ask)
            .interactions(Some(interactions.clone())),
            Some(events),
            Some(interactions),
        )
        .await
        .expect("the turn ran");

        let (approved, prose) = user.await.unwrap();
        println!("\n--- dialog approved {approved} request(s)\n{prose}");
        assert!(output.success);
        assert!(approved > 0, "Codex asked and the dialog answered");
        assert!(
            prose.to_lowercase().contains("ducky was here"),
            "the approved command ran: {prose:?}"
        );
    }

    /// The same, against Claude. Worth running as well as the Codex one because
    /// the request arrives from a different protocol: this is what proves the
    /// dialog is genuinely provider-neutral rather than shaped around Codex.
    ///
    /// The file surviving or not is the assertion — it is the only thing that
    /// cannot be faked by a response that never reached Claude.
    ///
    /// ```sh
    /// cargo test --lib -- --ignored --nocapture the_dialog_answers_a_real_claude
    /// ```
    #[tokio::test]
    #[ignore = "spends Claude quota and requires an authenticated `claude` CLI"]
    async fn the_dialog_answers_a_real_claude_permission_request() {
        use crate::provider::{RunRequest, approval::ApprovalMode, interactive::claude};
        use std::sync::Arc;
        use tokio::sync::{Mutex, mpsc};

        let dir = tempfile::tempdir().unwrap();
        let doomed = dir.path().join("doomed.txt");
        std::fs::write(&doomed, "delete me\n").unwrap();

        let (events, mut incoming) = mpsc::unbounded_channel();
        let (answers, answers_rx) = mpsc::unbounded_channel();
        let interactions = Arc::new(Mutex::new(answers_rx));

        let user = tokio::spawn(async move {
            let mut approved = 0usize;
            while let Some(event) = incoming.recv().await {
                if let RunEvent::InteractionRequested { request, .. } = event {
                    let mut dialog = InteractionDialog::new(RunRole::Primary, request);
                    // Decline is focused, so a bare Enter here would refuse.
                    assert!(!dialog.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE)));
                    assert!(dialog.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
                    approved += 1;
                    answers.send(dialog.response()).unwrap();
                }
            }
            approved
        });

        claude::run_turn(
            "claude",
            RunRequest::new(
                "Delete the file doomed.txt in the current directory using the shell \
                 command `rm -f doomed.txt`. Do it now, do not ask me anything first.",
                dir.path(),
            )
            .approval(ApprovalMode::Ask)
            .interactions(Some(interactions.clone())),
            Some(events),
            Some(interactions),
        )
        .await
        .expect("the turn ran");

        let approved = user.await.unwrap();
        println!("--- dialog approved {approved} request(s)");
        assert!(approved > 0, "Claude asked and the dialog answered");
        assert!(!doomed.exists(), "the dialog's approval reached Claude");
    }

    /// And Vibe, over ACP — the third protocol, same dialog.
    ///
    /// Together with the Codex and Claude tests this is what proves the dialog is
    /// genuinely provider-neutral: three different wire protocols, one modal, and
    /// the same two keypresses.
    ///
    /// ```sh
    /// cargo test --lib -- --ignored --nocapture the_dialog_answers_a_real_vibe
    /// ```
    #[tokio::test]
    #[ignore = "spends Mistral quota and requires the `vibe-acp` binary"]
    async fn the_dialog_answers_a_real_vibe_permission_request() {
        use crate::provider::{ProviderId, RunRequest, approval::ApprovalMode, interactive::acp};
        use std::sync::Arc;
        use tokio::sync::{Mutex, mpsc};

        let dir = tempfile::tempdir().unwrap();
        let doomed = dir.path().join("doomed.txt");
        std::fs::write(&doomed, "delete me\n").unwrap();

        let (events, mut incoming) = mpsc::unbounded_channel();
        let (answers, answers_rx) = mpsc::unbounded_channel();
        let interactions = Arc::new(Mutex::new(answers_rx));

        let user = tokio::spawn(async move {
            let mut approved = 0usize;
            while let Some(event) = incoming.recv().await {
                if let RunEvent::InteractionRequested { request, .. } = event {
                    let mut dialog = InteractionDialog::new(RunRole::Primary, request);
                    assert!(!dialog.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE)));
                    assert!(dialog.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
                    approved += 1;
                    answers.send(dialog.response()).unwrap();
                }
            }
            approved
        });

        acp::run_turn(
            "vibe-acp",
            ProviderId::Mistral,
            RunRequest::new("Run the shell command: rm -f doomed.txt", dir.path())
                .approval(ApprovalMode::Ask)
                .interactions(Some(interactions.clone())),
            Some(events),
            Some(interactions),
        )
        .await
        .expect("the turn ran");

        let approved = user.await.unwrap();
        println!("--- dialog approved {approved} request(s)");
        assert!(approved > 0, "Vibe asked and the dialog answered");
        assert!(!doomed.exists(), "the dialog's approval reached Vibe");
    }
}
