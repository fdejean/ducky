//! The modal that answers provider questions and approval requests.
//!
//! This is intentionally provider-neutral. Provider transports own protocol
//! details; the dialog receives an [`InteractionRequest`] and returns exactly
//! one typed [`InteractionResponse`] through the active turn's mailbox.

use super::*;
use crate::agent::interaction::{
    ApprovalDecision, InteractionKind, InteractionRequest, InteractionResponse,
};
use std::collections::BTreeMap;

pub(super) struct InteractionDialog {
    request: InteractionRequest,
    /// Which run stopped to ask. A turn can have a reviewer running beside the
    /// primary, and the answer belongs to whichever of them asked.
    role: RunRole,
    question: usize,
    choice: usize,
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
            answer: String::new(),
            answers: BTreeMap::new(),
            // A safety decision never defaults to approval.
            approve: false,
            session: false,
        }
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
            InteractionKind::Questions { .. } => {
                let question = self.current_question();
                let title = question
                    .map_or(" Provider question ", |question| question.header.as_str())
                    .to_owned();
                let body = question.map_or_else(String::new, |question| {
                    let choices = question
                        .options
                        .iter()
                        .enumerate()
                        .map(|(index, choice)| {
                            format!(
                                "{} {} — {}",
                                if index == self.choice { "›" } else { " " },
                                choice.label,
                                choice.description
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    let typed = if question.secret {
                        "[hidden]".to_owned()
                    } else {
                        self.answer.clone()
                    };
                    format!("{}\n\n{}\n\nAnswer: {typed}", question.prompt, choices)
                });
                (
                    title,
                    body,
                    "↑/↓ choose · type an answer · Enter continues · Esc declines",
                )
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

    fn accept_question(&mut self) -> bool {
        let Some(question) = self.current_question().cloned() else {
            return true;
        };
        let value = if !self.answer.trim().is_empty() {
            self.answer.clone()
        } else if let Some(choice) = question.options.get(self.choice) {
            choice.label.clone()
        } else {
            return false;
        };
        self.answers.insert(question.id, vec![value]);
        self.question += 1;
        self.choice = 0;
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
    let (_, body, _) = dialog.content();
    let body_height =
        wrapped_height(&Paragraph::new(body).wrap(Wrap { trim: false }), inner_width);
    // The body, then a row for the buttons and a row for the hint, then the
    // top and bottom border rows.
    let height = body_height.saturating_add(4);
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

impl<'a> App<'a> {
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
            .border_style(Style::default().fg(Color::Yellow))
            .title(Span::styled(
                title,
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ))
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let [content, buttons, hint] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        frame.render_widget(
            Paragraph::new(body)
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(Color::Gray)),
            content,
        );
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                button(" Approve ", dialog.approve, Color::Yellow),
                Span::raw("   "),
                button(" Decline ", !dialog.approve, Color::Cyan),
            ])),
            buttons,
        );
        frame.render_widget(
            Paragraph::new(Line::styled(footer, Style::default().fg(Color::DarkGray))),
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
                        },
                        Question {
                            id: "name".into(),
                            header: "Name".into(),
                            prompt: "Project name?".into(),
                            options: vec![],
                            allow_other: true,
                            secret: false,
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
