//! Native return handling must preserve the chat without routine status cards.
#![cfg(unix)]
use crossterm::event::{KeyCode, KeyModifiers};
use ducky_cli::{
    ProviderId,
    agent::event::RunEvent,
    history::{
        ChatMessage, ChatRole, ChatSummary, ChatTranscript, HistoryIndex, HistoryScope,
        ProviderHistory,
    },
    provider::handoff::{NativeExitStatus, SessionOutcome},
    ui::harness::{Fixture, Harness},
};
use std::{os::unix::process::ExitStatusExt, time::Duration};

struct NativeHistory(ChatTranscript);
impl ProviderHistory for NativeHistory {
    fn provider(&self) -> ProviderId {
        ProviderId::Claude
    }
    fn list(&self, _: &HistoryScope, _: usize) -> anyhow::Result<Vec<ChatSummary>> {
        Ok(vec![self.0.summary.clone()])
    }
    fn load(&self, _: &ChatSummary) -> anyhow::Result<ChatTranscript> {
        Ok(self.0.clone())
    }
}
fn history(fixture: Fixture) -> Fixture {
    let transcript = ChatTranscript {
        summary: ChatSummary {
            provider: ProviderId::Claude,
            native_id: "return-fixture".into(),
            title: "Native return fixture".into(),
            working_directory: Some(fixture.working_directory().to_path_buf()),
            updated_at: chrono::Utc::now(),
            source: fixture.working_directory().join("synthetic-history"),
        },
        messages: vec![
            ChatMessage {
                role: ChatRole::User,
                text: "initial prompt".into(),
            },
            ChatMessage {
                role: ChatRole::Assistant,
                text: "initial answer".into(),
            },
        ],
        truncated: false,
    };
    fixture.with_history(HistoryIndex::new(vec![Box::new(NativeHistory(transcript))]))
}
fn exited(code: i32) -> SessionOutcome {
    SessionOutcome::Exited(NativeExitStatus::from_process(
        std::process::ExitStatus::from_raw(code << 8),
    ))
}
fn assert_no_transition_cards(ui: &Harness<'_>) {
    for frame in ui.frames() {
        for card in [
            "Opening provider CLI",
            "Provider session detached",
            "Provider session closed",
        ] {
            assert!(
                !frame.contains(card),
                "routine handoff polluted transcript: {frame}"
            );
        }
    }
}

#[tokio::test]
async fn repeated_native_detach_and_successful_exit_keep_the_transcript_and_next_send_usable() {
    let (fixture, provider) =
        history(Fixture::new()).answering(ProviderId::Claude, "initial answer");
    provider.narrate([RunEvent::Started {
        session_id: Some("return-fixture".into()),
        model: None,
    }]);
    let mut ui = fixture.harness_sized(100, 40);
    ui.type_text("initial prompt").await;
    ui.press(KeyCode::Enter).await;
    let before = ui.text();
    ui.type_text("draft preserved").await;
    for outcome in [
        SessionOutcome::Detached,
        SessionOutcome::Detached,
        exited(0),
    ] {
        ui.queue_native_outcome(Ok(outcome));
        ui.press_with(KeyCode::Char('o'), KeyModifiers::CONTROL)
            .await;
        assert_eq!(ui.composer(), "draft preserved");
        assert!(ui.text().contains("initial answer"));
        assert!(!ui.text().contains("Provider conversation not refreshed"));
    }
    assert_eq!(ui.native_returns(), 3);
    assert_eq!(ui.native_handoffs().len(), 3);
    assert!(before.contains("initial answer"));
    ui.press(KeyCode::Enter).await;
    assert_eq!(provider.prompts().len(), 2);
    assert_eq!(
        provider.resumes(),
        vec![None, Some("return-fixture".into())]
    );
    assert!(!ui.quit_requested());
    assert_no_transition_cards(&ui);
}

#[tokio::test]
async fn running_takeover_returns_without_an_opening_or_detached_card() {
    let (fixture, provider) = history(Fixture::new()).answering_slowly(
        ProviderId::Claude,
        "late answer",
        Duration::from_millis(400),
    );
    provider.narrate([RunEvent::Started {
        session_id: Some("return-fixture".into()),
        model: None,
    }]);
    let mut ui = fixture.harness_sized(100, 40);
    ui.queue_native_outcome(Ok(SessionOutcome::Detached));
    ui.type_text("initial prompt").await;
    ui.queue_key_after(1, KeyCode::Char('o'), KeyModifiers::CONTROL);
    ui.press(KeyCode::Enter).await;
    assert_eq!(ui.native_returns(), 1);
    assert_eq!(ui.native_handoffs().len(), 1);
    assert!(!ui.text().contains("late answer"));
    assert_no_transition_cards(&ui);
}

#[tokio::test]
async fn native_failures_remain_visible_and_return_the_screen() {
    let (fixture, provider) =
        history(Fixture::new()).answering(ProviderId::Claude, "initial answer");
    provider.narrate([RunEvent::Started {
        session_id: Some("return-fixture".into()),
        model: None,
    }]);
    let mut ui = fixture.harness_sized(100, 40);
    ui.type_text("initial prompt").await;
    ui.press(KeyCode::Enter).await;
    ui.queue_native_outcome(Ok(exited(7)));
    ui.press_with(KeyCode::Char('o'), KeyModifiers::CONTROL)
        .await;
    assert!(ui.text().contains("Provider session failed"));
    assert!(ui.text().contains("Some(7)"));
    ui.queue_native_outcome(Err(anyhow::anyhow!("synthetic launch failure")));
    ui.press_with(KeyCode::Char('o'), KeyModifiers::CONTROL)
        .await;
    assert!(ui.text().contains("synthetic launch failure"));
    assert_eq!(ui.native_returns(), 2);
    assert_no_transition_cards(&ui);
}

#[tokio::test]
async fn a_completed_fixture_turn_never_launches_its_configured_native_cli_in_background() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let command = directory.path().join("native-cli");
    std::fs::write(&command, "#!/bin/sh\nprintf started > \"$0.started\"\n").unwrap();
    std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = ducky_cli::Config::default();
    config
        .providers
        .get_mut(&ProviderId::Claude)
        .unwrap()
        .command = command.to_string_lossy().into_owned();
    let (fixture, provider) =
        Fixture::with_config(config).answering(ProviderId::Claude, "fixture answer");
    provider.narrate([RunEvent::Started {
        session_id: Some("fixture-native-id".into()),
        model: None,
    }]);
    let mut ui = fixture.harness_sized(100, 40);
    ui.type_text("fixture request").await;
    ui.press(KeyCode::Enter).await;
    assert!(ui.text().contains("fixture answer"));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !directory.path().join("native-cli.started").exists(),
        "UI fixture launched a native CLI outside its provider adapter seam"
    );
}

#[tokio::test]
async fn failure_to_refresh_native_history_still_reports_an_actionable_error() {
    let (fixture, provider) = Fixture::new().answering(ProviderId::Claude, "initial answer");
    provider.narrate([RunEvent::Started {
        session_id: Some("missing-native-fixture".into()),
        model: None,
    }]);
    let mut ui = fixture.harness_sized(100, 40);
    ui.type_text("initial prompt").await;
    ui.press(KeyCode::Enter).await;
    ui.queue_native_outcome(Ok(exited(0)));
    ui.press_with(KeyCode::Char('o'), KeyModifiers::CONTROL)
        .await;
    assert!(ui.text().contains("Provider conversation not refreshed"));
    assert!(ui.text().contains("no history reader for claude"));
    assert_eq!(ui.native_returns(), 1);
    assert_no_transition_cards(&ui);
}
