//! Failures must settle the screen, and a failed review must not lose an answer.

use async_trait::async_trait;
use crossterm::event::KeyCode;
use ducky_cli::agent::{
    event::RunEvent,
    tree::{RunRole, State},
};
use ducky_cli::provider::{
    AgentAdapter, EventSink, QuotaKnowledge, RunRequest, approval::ApprovalMode,
};
use ducky_cli::store::SessionStatus;
use ducky_cli::ui::harness::Fixture;
use ducky_cli::{AgentEvent, AgentOutput, ProviderId, ProviderStatus};
use std::sync::{Arc, Mutex};

struct FailingProvider {
    launch_error: bool,
    approvals: Mutex<Vec<ApprovalMode>>,
}

impl FailingProvider {
    fn new(launch_error: bool) -> Arc<Self> {
        Arc::new(Self {
            launch_error,
            approvals: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl AgentAdapter for FailingProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Codex
    }

    async fn status(&self) -> ProviderStatus {
        ProviderStatus {
            id: self.id(),
            enabled: true,
            installed: true,
            version: None,
            quota: QuotaKnowledge::Unknown,
            cooldown_until: None,
            last_error: None,
        }
    }

    async fn execute(
        &self,
        request: RunRequest<'_>,
        events: Option<EventSink>,
    ) -> anyhow::Result<AgentOutput> {
        self.approvals.lock().unwrap().push(request.approval);
        if let Some(events) = events {
            let _ = events.send(RunEvent::ToolStarted {
                path: Default::default(),
                call: "failed-tool".into(),
                name: "Read".into(),
                summary: "test.rs".into(),
            });
        }
        if self.launch_error {
            anyhow::bail!("synthetic launch failure");
        }
        Ok(AgentOutput {
            provider: self.id(),
            events: vec![AgentEvent::Stderr("synthetic provider refusal".into())],
            success: false,
            exit_code: Some(1),
        })
    }
}

#[tokio::test]
async fn failed_primary_runs_stop_spinning_and_report_the_reason() {
    for launch_error in [false, true] {
        let fixture = Fixture::new().with_adapter(FailingProvider::new(launch_error));
        let mut ui = fixture.harness_sized(120, 40);
        ui.type_text("hello").await;
        ui.press(KeyCode::Enter).await;
        let frame = ui.text();
        assert!(frame.contains("Request failed"), "{frame}");
        assert!(
            frame.contains(if launch_error {
                "synthetic launch failure"
            } else {
                "synthetic provider refusal"
            }),
            "{frame}"
        );
        assert!(
            !frame.contains("thinking"),
            "a finished failure must not spin: {frame}"
        );
        assert_eq!(
            fixture.store().recent_sessions(1).unwrap()[0].status,
            SessionStatus::Failed
        );
    }
}

#[tokio::test]
async fn reviewer_failures_leave_the_primary_answer_saved_and_report_the_review_error() {
    for launch_error in [false, true] {
        let reviewer = FailingProvider::new(launch_error);
        let (fixture, _) = Fixture::new().answering(ProviderId::Claude, "primary work completed");
        let fixture = fixture.with_adapter(reviewer.clone());
        let mut ui = fixture.harness_sized(120, 45);
        for message in ["/use claude", "/review", "hello"] {
            ui.type_text(message).await;
            ui.press(KeyCode::Enter).await;
        }
        let frame = ui.text();
        assert!(frame.contains("primary work completed"), "{frame}");
        assert!(frame.contains("Review failed"), "{frame}");
        assert!(
            !frame.contains("Request failed"),
            "the primary succeeded: {frame}"
        );
        assert!(!frame.contains("thinking"), "{frame}");
        let store = fixture.store();
        let summaries = store.recent_conversations(None, 10).unwrap();
        assert_eq!(
            summaries.len(),
            1,
            "the primary answer must remain restorable"
        );
        let conversation = store.load_conversation(&summaries[0].id).unwrap();
        assert_eq!(conversation.turns.len(), 1);
        assert_eq!(
            conversation.turns[0].answer().unwrap().root.text(),
            "primary work completed"
        );
        let review = conversation.turns[0]
            .runs
            .iter()
            .find(|run| run.role == RunRole::Reviewer)
            .unwrap();
        assert_eq!(review.state, State::Failed);
        assert_eq!(
            store.recent_sessions(1).unwrap()[0].status,
            SessionStatus::Complete
        );
    }
}

#[tokio::test]
async fn a_reviewer_is_read_only_even_if_the_primary_is_auto_approved() {
    let reviewer = FailingProvider::new(false);
    let (fixture, primary) = Fixture::new().answering(ProviderId::Claude, "primary work completed");
    let fixture = fixture.with_adapter(reviewer.clone());
    let mut ui = fixture.harness();
    for message in ["/use claude", "/review"] {
        ui.type_text(message).await;
        ui.press(KeyCode::Enter).await;
    }
    ui.press_times(KeyCode::BackTab, 3).await;
    ui.type_text("hello").await;
    ui.press(KeyCode::Enter).await;
    assert_eq!(primary.modes(), [ApprovalMode::AutoApprove]);
    assert_eq!(*reviewer.approvals.lock().unwrap(), [ApprovalMode::Plan]);
}
